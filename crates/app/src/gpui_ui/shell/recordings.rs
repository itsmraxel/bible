use super::*;
use crate::sermon;

impl BibleAppShell {
    // Replacing the task cancels delivery of stale scans.
    pub(super) fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        let Some(b) = &self.backend else { return };
        let home = b.library.data_dir().to_owned();
        self.catalog_task = Some(cx.spawn(async move |this, cx| {
            let catalog = cx.background_spawn(async move { sermon::list_recent_sermons(&home, 200) }).await;
            let _ = this.update(cx, |s, cx| {
                s.pages.catalog = catalog;
                s.pages.transcript = None;
                s.refresh_transcript(cx);
                cx.notify();
            });
        }));
    }

    pub(super) fn refresh_transcript(&mut self, cx: &mut Context<Self>) {
        self.transcript_task = None;
        if self.active_page != Page::Sermons {
            return;
        }
        let query = self.search_input.read(cx).value();
        let filtered = super::super::pages::filter_sermons(&self.pages.catalog, query);
        let Some(dir) = self
            .pages
            .selected_sermon
            .as_ref()
            .filter(|d| filtered.iter().any(|s| &s.dir == *d))
            .cloned()
            .or_else(|| filtered.first().map(|s| s.dir.clone()))
        else {
            return;
        };
        if self.pages.transcript.as_ref().is_some_and(|(d, _)| d == &dir) {
            return;
        }
        self.transcript_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let items = sermon::load_best_transcript(&dir)
                        .map(|(clean, _, md)| (clean, sermon::parse_transcript_markdown(&md)));
                    (dir, items)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.pages.transcript = Some(result);
                cx.notify();
            });
        }));
    }

    pub(super) fn report_audio_loss(&mut self, cx: &mut Context<Self>) {
        let (recording, speech) = crate::stt::audio::take_losses();
        if recording > 0 {
            self.push_toast(format!("Recording has gaps. Lost {recording} audio samples."), cx);
        }
        if speech > 0 {
            self.push_toast(format!("Live transcription skipped {speech} audio samples."), cx);
        }
    }
}
