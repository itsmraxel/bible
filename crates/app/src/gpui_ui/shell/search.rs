use super::*;

impl BibleAppShell {
    pub(super) fn search(&mut self, q: &str, cx: &mut Context<Self>) {
        self.search_task = None;
        self.submit_pending = false;
        self.sidebar.set_matches(Default::default());
        if q.trim().is_empty() {
            return;
        }
        let Some(b) = &self.backend else { return };
        let id = b.settings.translation.clone();
        let primary = b.library.get(&id).cloned();
        let fallback = b.library.get(bible_core::bundled::DEFAULT_ID).cloned();
        let whole = b.settings.whole_words;
        let scope = self.sidebar.search_scope;
        let query = q.to_owned();
        self.sidebar.searching = true;
        self.search_task = Some(cx.spawn(async move |this, cx| {
            let hits = cx
                .background_spawn(async move {
                    let Some(trans) = primary
                        .and_then(|entry| entry.load().ok())
                        .or_else(|| fallback.and_then(|entry| entry.load().ok()))
                    else {
                        return Default::default();
                    };
                    crate::gpui_ui::sidebar::Matches::run(trans, &query, scope, whole)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                let valid = s.settings().is_some_and(|b| b.translation == id && b.whole_words == whole);
                s.sidebar.set_matches(if valid { hits } else { Default::default() });
                if std::mem::take(&mut s.submit_pending) && valid && s.sidebar.search_total > 0 {
                    s.handle_sidebar_event(SidebarEvent::SelectSearchHit(0), cx);
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn on_sidebar_search_input(&mut self, event: &TextInputEvent, cx: &mut Context<Self>) {
        match event {
            TextInputEvent::Changed(q) => {
                if let Some(b) = &self.backend {
                    self.reader.search_query = if q.trim().is_empty() { None } else { Some(q.clone()) };
                    self.reader.whole_words = b.settings.whole_words;
                }
                self.search(q, cx);
                cx.notify();
            }
            TextInputEvent::Submit(_) => {
                if self.sidebar.searching {
                    self.submit_pending = true;
                    return;
                }
                if let Some(vref) = self.sidebar.step_search(1) {
                    self.jump_to(vref.chapter_idx(), vref.verse, true, cx);
                    self.reader.trigger_flash(vref);
                }
            }
            TextInputEvent::Escape => {
                self.reader.search_query = None;
                cx.notify();
            }
        }
    }

    pub fn handle_sidebar_event(&mut self, event: SidebarEvent, cx: &mut Context<Self>) {
        match event {
            SidebarEvent::SelectTab(tab) => {
                self.sidebar.tab = tab;
                if let Some(b) = &mut self.backend {
                    b.settings.sidebar_tab = tab;
                    b.save();
                }
                cx.notify();
            }
            SidebarEvent::JumpChapter(ch, verse) => {
                self.jump_to(ch, verse, true, cx);
            }
            SidebarEvent::TogglePin(book) => {
                if let Some(b) = &mut self.backend {
                    if b.settings.is_pinned(book) {
                        b.settings.unpin_book(book);
                    } else {
                        b.settings.pin_book(book);
                    }
                    b.save();
                }
                cx.notify();
            }
            SidebarEvent::SetGrouping(grouping) => {
                if let Some(b) = &mut self.backend {
                    b.settings.book_grouping = grouping;
                    b.save();
                }
                cx.notify();
            }
            SidebarEvent::ToggleExpandBook(book) => {
                self.sidebar.expanded_book =
                    if self.sidebar.expanded_book == Some(book) { None } else { Some(book) };
                cx.notify();
            }
            SidebarEvent::ToggleGroupCollapse(name) => {
                if !self.sidebar.collapsed_groups.remove(name) {
                    self.sidebar.collapsed_groups.insert(name);
                }
                cx.notify();
            }
            SidebarEvent::SetSearchScope(scope) => {
                self.sidebar.search_scope = scope;
                let q = self.sidebar.search_input.read(cx).value().to_string();
                self.search(&q, cx);
                cx.notify();
            }
            SidebarEvent::ToggleWholeWords => {
                let q = self.sidebar.search_input.read(cx).value().to_string();
                if let Some(b) = &mut self.backend {
                    b.settings.whole_words = !b.settings.whole_words;
                    b.save();
                    self.reader.whole_words = b.settings.whole_words;
                    self.search(&q, cx);
                }
                cx.notify();
            }
            SidebarEvent::SelectSearchHit(i) => {
                self.sidebar.search_active_hit = Some(i);
                if let Some(vref) = self.sidebar.search_hits.verse(i) {
                    self.jump_to(vref.chapter_idx(), vref.verse, true, cx);
                    self.reader.trigger_flash(vref);
                }
            }
            SidebarEvent::ClearSearch => {
                self.sidebar.search_input.update(cx, |i, cx| i.set_value("", cx));
                self.search("", cx);
                self.sidebar.search_total = 0;
                self.sidebar.search_active_hit = None;
                self.reader.search_query = None;
                cx.notify();
            }
            SidebarEvent::OpenPage(page) => {
                self.on_open_page(page, cx);
            }
        }
    }

    // --- Action handlers ---
}
