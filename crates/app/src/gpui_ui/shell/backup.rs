use super::*;
use bible_core::study::{Include, now, rfc3339};
use std::{fs, io::Write, path::Path, time::Duration};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Backup {
    Automatic,
    Manual,
    BeforeErase,
}

fn due(last: Option<i64>, weekly: bool, time: i64) -> bool {
    last.is_none_or(|at| time.saturating_sub(at) >= 86400 * if weekly { 7 } else { 1 })
}

fn publish(dir: &Path, study: StudyStore, translation: &str) -> anyhow::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let stamp = rfc3339(now()).replace(':', "-");
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.subsec_nanos();
    let path = dir.join(format!("study-{stamp}-{nonce:09}.json"));
    let temp = path.with_extension("tmp");
    let json = study.export_json_with(translation, |_| None, Include::EVERYTHING)?;
    let mut out = fs::File::create_new(&temp)?;
    let write = || -> anyhow::Result<()> {
        out.write_all(json.as_bytes())?;
        out.sync_all()?;
        drop(out);
        let mut restored = StudyStore::open_in_memory()?;
        restored.import_json(&fs::read_to_string(&temp)?)?;
        anyhow::ensure!(restored.same_study_data(&study), "backup did not round-trip");
        fs::rename(&temp, &path)?;
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    };
    if let Err(e) = write() {
        let _ = fs::remove_file(temp);
        return Err(e);
    }
    let mut previous: Vec<_> = fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p != &path && crate::app::is_backup(p))
        .collect();
    previous.sort();
    for old in previous.iter().rev().skip(9) {
        fs::remove_file(old)?;
    }
    Ok(path)
}

impl BibleAppShell {
    pub(super) fn schedule_backups(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |s, cx| s.start_backup(Backup::Automatic, cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(3600)).await;
            }
        })
        .detach();
    }

    pub(super) fn start_backup(&mut self, mode: Backup, cx: &mut Context<Self>) {
        if self.backup_busy {
            if mode != Backup::Automatic {
                self.push_toast("Backup in progress. Try again shortly.", cx);
            }
            return;
        }
        let Some(b) = &self.backend else { return };
        let auto = mode == Backup::Automatic;
        if auto && !b.settings.backup_auto {
            return;
        }
        let dir = b.library.data_dir().to_path_buf();
        let weekly = b.settings.backup_weekly;
        self.backup_busy = true;
        cx.spawn(async move |this, cx| {
            let check_dir = dir.clone();
            if auto
                && !cx
                    .background_spawn(async move {
                        due(crate::app::last_backup(&check_dir).map(|v| v.0), weekly, now())
                    })
                    .await
            {
                let _ = this.update(cx, |s, _| s.backup_busy = false);
                return;
            }
            let Ok(Some((snapshot, id))) = this.update(cx, |s, _| {
                s.backend.as_ref().map(|b| (b.study.snapshot(), b.settings.translation.clone()))
            }) else {
                return;
            };
            let version = snapshot.generation();
            let result =
                cx.background_spawn(async move { publish(&dir.join("backups"), snapshot, &id) }).await;
            let _ = this.update(cx, |s, cx| {
                s.backup_busy = false;
                let msg = match result {
                    Err(e) => format!("Backup failed. Data retained. {e}"),
                    Ok(_) if auto => return,
                    Ok(path) if mode == Backup::Manual => format!("Backup saved to {}", path.display()),
                    Ok(_) => {
                        let Some(b) = &mut s.backend else { return };
                        if b.study.generation() != version {
                            "Study data changed during backup. Erase cancelled.".into()
                        } else {
                            match b.study.erase_all() {
                                Ok(()) => {
                                    s.reading_tracker = Default::default();
                                    "Erased study data (backup saved first)".into()
                                }
                                Err(e) => format!("Erase failed (backup saved) {e}"),
                            }
                        }
                    }
                };
                s.push_toast(msg, cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_restores_every_category_and_respects_schedule() {
        assert!(due(None, true, 0));
        assert!(due(Some(0), false, 86400));
        assert!(!due(Some(0), true, 86400));
        assert!(due(Some(0), true, 7 * 86400));
        let dir = std::env::temp_dir().join(format!("heph-recovery-{}-{}", std::process::id(), now()));
        let mut s = StudyStore::open_in_memory().unwrap();
        let v = bible_core::VerseRef::new(BookId(42), 3, 16);
        s.set_note(v, "saved").unwrap();
        s.set_bookmark(v, Some("mark")).unwrap();
        s.set_highlight(v, Some(HighlightColor::Green)).unwrap();
        s.record_reading(&bible_core::study::ReadingSession {
            started: 1700000000,
            book: v.book,
            chapter: 3,
            translation: "kjv".into(),
            seconds: 42,
            furthest: 16,
            verses: 36,
        })
        .unwrap();
        let file = publish(&dir, s.snapshot(), "kjv").unwrap();
        s.erase_all().unwrap();
        s.import_json(&fs::read_to_string(file).unwrap()).unwrap();
        assert_eq!(s.counts(), (1, 1, 1));
        assert_eq!(s.reading_since(0)[0].seconds, 42);
        fs::remove_dir_all(dir).unwrap();
    }
}
