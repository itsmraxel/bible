//! Build a new synthetic profile without touching the user's app directory.
use bible_core::{
    VerseRef,
    books::{CHAPTER_COUNT, ChapterIdx},
    study::StudyStore,
};
use std::{fs, path::PathBuf};

fn main() -> anyhow::Result<()> {
    let dir = PathBuf::from(std::env::args_os().nth(1).expect("new directory"));
    fs::create_dir(&dir)?;
    let mut store = StudyStore::open(&dir.join("study.sqlite"))?;
    store.atomic(|store| {
        let mut n = 0;
        for idx in 0..CHAPTER_COUNT {
            let ch = ChapterIdx(idx as u16);
            for v in 1..=ch.kjv_verses() {
                store.set_note(
                    VerseRef::new(ch.book(), ch.chapter(), v),
                    "Synthetic study entry for the populated benchmark.",
                )?;
                n += 1;
                if n == 10000 {
                    return Ok(());
                }
            }
        }
        anyhow::bail!("not enough verses")
    })?;
    store.set_setting(
        "app",
        r#"{"translation":"kjv","sidebar_open":true,"sidebar_tab":"Study","onboarded":true}"#,
    )?;
    for i in 0..200 {
        let folder = dir.join("sermons").join(format!("sample-{i:03}"));
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("transcript.md"), "Synthetic transcript")?;
    }
    Ok(())
}
