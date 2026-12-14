//! Reusable GPUI `TextInput` entity built on `EntityInputHandler`.
//!
//! Used across the toolbar search field, sidebar filters, `⌘K` command palette, presenter quick
//! jump, note popover, Notes page multi-line editor, and Settings fields.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, IntoElement, KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render,
    ShapedLine, SharedString, Style, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, actions,
    div, fill, point, prelude::*, px, relative, size,
};
use unicode_segmentation::UnicodeSegmentation;

use super::theme::{self, Palette, Theme, radius, space, text};

/// Key-context name for [`TextInput`] keybindings.
pub const KEY_CONTEXT: &str = "BibleTextInput";

actions!(
    bible_text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        SelectAll,
        Home,
        End,
        Paste,
        Cut,
        Copy,
        Submit,
        Newline,
        Escape,
    ]
);

/// Registers standard editing keybindings for every [`TextInput`] in the app.
pub fn register_keybindings(cx: &mut App) {
    let mac = cfg!(target_os = "macos");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, Some(KEY_CONTEXT)),
        KeyBinding::new("delete", Delete, Some(KEY_CONTEXT)),
        KeyBinding::new("left", Left, Some(KEY_CONTEXT)),
        KeyBinding::new("right", Right, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-left", SelectLeft, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-right", SelectRight, Some(KEY_CONTEXT)),
        KeyBinding::new("alt-left", WordLeft, Some(KEY_CONTEXT)),
        KeyBinding::new("alt-right", WordRight, Some(KEY_CONTEXT)),
        KeyBinding::new("alt-shift-left", SelectWordLeft, Some(KEY_CONTEXT)),
        KeyBinding::new("alt-shift-right", SelectWordRight, Some(KEY_CONTEXT)),
        KeyBinding::new(if mac { "cmd-a" } else { "ctrl-a" }, SelectAll, Some(KEY_CONTEXT)),
        KeyBinding::new(if mac { "cmd-v" } else { "ctrl-v" }, Paste, Some(KEY_CONTEXT)),
        KeyBinding::new(if mac { "cmd-c" } else { "ctrl-c" }, Copy, Some(KEY_CONTEXT)),
        KeyBinding::new(if mac { "cmd-x" } else { "ctrl-x" }, Cut, Some(KEY_CONTEXT)),
        KeyBinding::new("home", Home, Some(KEY_CONTEXT)),
        KeyBinding::new("end", End, Some(KEY_CONTEXT)),
        KeyBinding::new(if mac { "cmd-left" } else { "ctrl-left" }, Home, Some(KEY_CONTEXT)),
        KeyBinding::new(if mac { "cmd-right" } else { "ctrl-right" }, End, Some(KEY_CONTEXT)),
        KeyBinding::new("enter", Submit, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-enter", Newline, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", Escape, Some(KEY_CONTEXT)),
    ]);
}

/// Events emitted by [`TextInput`] for parent views via `cx.subscribe(...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextInputEvent {
    Changed(String),
    Submit(String),
    Escape,
}

impl EventEmitter<TextInputEvent> for TextInput {}

struct LineLayout {
    byte_range: Range<usize>,
    shaped: ShapedLine,
}

/// Single reusable GPUI text input supporting single-line and multi-line editing, selection,
/// clipboard operations, IME composition, and token-driven styling.
pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    multiline: bool,
    theme: Theme,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_lines: Vec<LineLayout>,
    last_line_height: Pixels,
    last_bounds: Option<Bounds<Pixels>>,
    scroll_x: Pixels,
    is_selecting: bool,
}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, theme: Theme, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: SharedString::default(),
            placeholder: placeholder.into(),
            multiline: false,
            theme,
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_lines: Vec::new(),
            last_line_height: px(text::UI.line_height),
            last_bounds: None,
            scroll_x: px(0.0),
            is_selecting: false,
        }
    }

    pub fn multiline(mut self, multiline: bool) -> Self {
        self.multiline = multiline;
        self
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    pub fn set_placeholder(&mut self, placeholder: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.placeholder = placeholder.into();
        cx.notify();
    }

    pub fn value(&self) -> &str {
        self.content.as_ref()
    }

    pub fn set_value(&mut self, value: impl Into<SharedString>, cx: &mut Context<Self>) {
        let value = value.into();
        let len = value.len();
        self.content = value;
        self.selected_range = len..len;
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll_x = px(0.0);
        cx.notify();
    }

    pub fn clear(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.content.is_empty() {
            return;
        }
        self.content = SharedString::default();
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll_x = px(0.0);
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed(String::new()));
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
    }

    pub fn selected_range(&self) -> Range<usize> {
        self.selected_range.clone()
    }

    pub fn cursor_offset(&self) -> usize {
        if self.selection_reversed { self.selected_range.start } else { self.selected_range.end }
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx);
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
    }

    fn word_left(&mut self, _: &WordLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.previous_word_boundary(self.cursor_offset()), window, cx);
    }

    fn word_right(&mut self, _: &WordRight, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.next_word_boundary(self.cursor_offset()), window, cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_word_boundary(self.cursor_offset()), window, cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_word_boundary(self.cursor_offset()), window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx);
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if prev == self.cursor_offset() {
                return;
            }
            self.select_to(prev, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if next == self.cursor_offset() {
                return;
            }
            self.select_to(next, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        if self.multiline {
            self.replace_text_in_range(None, "\n", window, cx);
        } else {
            cx.emit(TextInputEvent::Submit(self.content.to_string()));
        }
    }

    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        if self.multiline {
            self.replace_text_in_range(None, "\n", window, cx);
        } else {
            cx.emit(TextInputEvent::Submit(self.content.to_string()));
        }
    }

    fn escape(&mut self, _: &Escape, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(TextInputEvent::Escape);
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let clean = if self.multiline {
                text.replace("\r\n", "\n")
            } else {
                text.replace("\r\n", " ").replace(['\n', '\r'], " ")
            };
            self.replace_text_in_range(None, &clean, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        self.is_selecting = true;
        let index = self.index_for_mouse_position(event.position);
        if event.click_count >= 3 {
            self.move_to(0, window, cx);
            self.select_to(self.content.len(), window, cx);
        } else if event.click_count == 2 {
            let start = self.previous_word_boundary(index);
            let end = self.next_word_boundary(index);
            self.move_to(start, window, cx);
            self.select_to(end, window, cx);
        } else if event.modifiers.shift {
            self.select_to(index, window, cx);
        } else {
            self.move_to(index, window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), window, cx);
        }
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        let clamped = offset.min(self.content.len());
        self.selected_range = clamped..clamped;
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        let clamped = offset.min(self.content.len());
        if self.selection_reversed {
            self.selected_range.start = clamped;
        } else {
            self.selected_range.end = clamped;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() || self.last_lines.is_empty() {
            return 0;
        }
        let Some(bounds) = self.last_bounds else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        let lh = self.last_line_height.max(px(1.0));
        let row = (((position.y - bounds.top()) / lh).floor().max(0.0) as usize)
            .min(self.last_lines.len().saturating_sub(1));
        let line = &self.last_lines[row];
        let local_x = position.x - bounds.left() + self.scroll_x;
        let local_idx = line.shaped.closest_index_for_x(local_x);
        (line.byte_range.start + local_idx).min(self.content.len())
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;
        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }
        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;
        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }
        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }

    fn previous_word_boundary(&self, offset: usize) -> usize {
        let prefix = &self.content[..offset.min(self.content.len())];
        let trimmed = prefix.trim_end_matches(|c: char| !c.is_alphanumeric());
        if trimmed.is_empty() {
            return 0;
        }
        trimmed
            .rfind(|c: char| !c.is_alphanumeric())
            .map(|i| i + trimmed[i..].chars().next().map_or(1, char::len_utf8))
            .unwrap_or(0)
    }

    fn next_word_boundary(&self, offset: usize) -> usize {
        let len = self.content.len();
        let start = offset.min(len);
        let rest = &self.content[start..];
        let mut chars = rest.char_indices().peekable();
        while let Some(&(_, c)) = chars.peek() {
            if c.is_alphanumeric() {
                break;
            }
            chars.next();
        }
        while let Some(&(i, c)) = chars.peek() {
            if !c.is_alphanumeric() {
                return start + i;
            }
            chars.next();
        }
        len
    }

    fn palette(&self) -> &'static Palette {
        theme::active_palette(self.theme)
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(&self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let sanitized;
        let inserted = if self.multiline {
            new_text
        } else if new_text.contains(['\n', '\r']) {
            sanitized = new_text.replace("\r\n", " ").replace(['\n', '\r'], " ");
            &sanitized
        } else {
            new_text
        };

        let mut updated =
            String::with_capacity(self.content.len() - (range.end - range.start) + inserted.len());
        updated.push_str(&self.content[..range.start]);
        updated.push_str(inserted);
        updated.push_str(&self.content[range.end..]);
        let cursor = range.start + inserted.len();
        self.content = updated.clone().into();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed(updated));
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let mut updated =
            String::with_capacity(self.content.len() - (range.end - range.start) + new_text.len());
        updated.push_str(&self.content[..range.start]);
        updated.push_str(new_text);
        updated.push_str(&self.content[range.end..]);
        self.content = updated.clone().into();
        self.marked_range = (!new_text.is_empty()).then_some(range.start..range.start + new_text.len());

        let insertion_start_utf16 = self.offset_to_utf16(range.start);
        let inserted_len_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|sel| {
                self.range_from_utf16(
                    &(insertion_start_utf16 + sel.start.min(inserted_len_utf16)
                        ..insertion_start_utf16 + sel.end.min(inserted_len_utf16)),
                )
            })
            .unwrap_or(range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Changed(updated));
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        let (row, line) = self
            .last_lines
            .iter()
            .enumerate()
            .find(|(_, l)| range.start >= l.byte_range.start && range.start <= l.byte_range.end)?;
        let top = bounds.top() + self.last_line_height * row as f32;
        let start_x = line.shaped.x_for_index(range.start - line.byte_range.start) - self.scroll_x;
        let end_local = range.end.min(line.byte_range.end).saturating_sub(line.byte_range.start);
        let end_x = line.shaped.x_for_index(end_local) - self.scroll_x;
        Some(Bounds::from_corners(
            point(bounds.left() + start_x, top),
            point(bounds.left() + end_x, top + self.last_line_height),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx).into_iter().collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let bounds = self.last_bounds?;
        if !bounds.contains(&point) {
            return None;
        }
        let utf8 = self.index_for_mouse_position(point);
        Some(self.offset_to_utf16(utf8))
    }
}

struct TextCanvas {
    input: Entity<TextInput>,
}

struct TextPrepaint {
    lines: Vec<LineLayout>,
    line_height: Pixels,
    scroll_x: Pixels,
    selections: Vec<PaintQuad>,
    cursor: Option<PaintQuad>,
}

impl Element for TextCanvas {
    type RequestLayoutState = ();
    type PrepaintState = TextPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let input = self.input.read(cx);
        let line_count = if input.multiline { input.content.split('\n').count().max(3) } else { 1 };
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = (window.line_height() * line_count as f32).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let p = input.palette();
        let content = input.content.clone();
        let placeholder = input.placeholder.clone();
        let selected_range = input.selected_range.clone();
        let marked_range = input.marked_range.clone();
        let cursor_offset = input.cursor_offset();
        let multiline = input.multiline;
        let prev_scroll_x = input.scroll_x;
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();

        let mut lines = Vec::new();
        if content.is_empty() {
            let run = TextRun {
                len: placeholder.len(),
                font: style.font(),
                color: p.ink_3,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(placeholder, font_size, &[run], None);
            lines.push(LineLayout { byte_range: 0..0, shaped });
        } else {
            let raw_lines: Vec<Range<usize>> = if multiline {
                let mut ranges = Vec::new();
                let mut start = 0;
                for part in content.split('\n') {
                    let end = start + part.len();
                    ranges.push(start..end);
                    start = end + 1;
                }
                ranges
            } else {
                std::iter::once(0..content.len()).collect()
            };

            for byte_range in raw_lines {
                let slice: SharedString = content[byte_range.clone()].to_string().into();
                let base_run = TextRun {
                    len: slice.len(),
                    font: style.font(),
                    color: p.ink,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let runs = if let Some(marked) = marked_range.as_ref() {
                    let m_start = marked.start.max(byte_range.start).min(byte_range.end) - byte_range.start;
                    let m_end = marked.end.max(byte_range.start).min(byte_range.end) - byte_range.start;
                    if m_end > m_start {
                        vec![
                            TextRun { len: m_start, ..base_run.clone() },
                            TextRun {
                                len: m_end - m_start,
                                underline: Some(UnderlineStyle {
                                    color: Some(p.ink),
                                    thickness: px(1.0),
                                    wavy: false,
                                }),
                                ..base_run.clone()
                            },
                            TextRun { len: slice.len() - m_end, ..base_run },
                        ]
                        .into_iter()
                        .filter(|r| r.len > 0)
                        .collect()
                    } else {
                        vec![base_run]
                    }
                } else {
                    vec![base_run]
                };
                let shaped = window.text_system().shape_line(slice, font_size, &runs, None);
                lines.push(LineLayout { byte_range, shaped });
            }
        }

        // Compute horizontal scroll for single-line inputs so the caret stays visible.
        let mut scroll_x = if multiline || content.is_empty() { px(0.0) } else { prev_scroll_x };
        if !multiline && !content.is_empty() {
            let caret_x = lines[0].shaped.x_for_index(cursor_offset);
            let avail = bounds.size.width.max(px(1.0));
            if caret_x - scroll_x > avail - px(2.0) {
                scroll_x = (caret_x - avail + px(2.0)).max(px(0.0));
            } else if caret_x < scroll_x {
                scroll_x = caret_x.max(px(0.0));
            }
        }

        let mut selections = Vec::new();
        let mut cursor = None;
        if selected_range.is_empty() {
            for (row, line) in lines.iter().enumerate() {
                if content.is_empty()
                    || (cursor_offset >= line.byte_range.start && cursor_offset <= line.byte_range.end)
                {
                    let x = if content.is_empty() {
                        px(0.0)
                    } else {
                        line.shaped.x_for_index(cursor_offset - line.byte_range.start) - scroll_x
                    };
                    let top = bounds.top() + line_height * row as f32;
                    cursor = Some(fill(
                        Bounds::new(point(bounds.left() + x, top), size(px(1.5), line_height)),
                        p.accent,
                    ));
                    break;
                }
            }
        } else {
            for (row, line) in lines.iter().enumerate() {
                let s = selected_range.start.max(line.byte_range.start);
                let e = selected_range.end.min(line.byte_range.end);
                if e > s {
                    let top = bounds.top() + line_height * row as f32;
                    let x1 = line.shaped.x_for_index(s - line.byte_range.start) - scroll_x;
                    let x2 = line.shaped.x_for_index(e - line.byte_range.start) - scroll_x;
                    selections.push(fill(
                        Bounds::from_corners(
                            point(bounds.left() + x1, top),
                            point(bounds.left() + x2, top + line_height),
                        ),
                        p.selection,
                    ));
                }
            }
        }

        TextPrepaint { lines, line_height, scroll_x, selections, cursor }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(&focus_handle, ElementInputHandler::new(bounds, self.input.clone()), cx);

        for sel in prepaint.selections.drain(..) {
            window.paint_quad(sel);
        }
        for (row, line) in prepaint.lines.iter().enumerate() {
            let origin =
                point(bounds.left() - prepaint.scroll_x, bounds.top() + prepaint.line_height * row as f32);
            let _ = line.shaped.paint(origin, prepaint.line_height, TextAlign::Left, None, window, cx);
        }
        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }

        let lines = std::mem::take(&mut prepaint.lines);
        let lh = prepaint.line_height;
        let scroll_x = prepaint.scroll_x;
        self.input.update(cx, |input, _cx| {
            input.last_lines = lines;
            input.last_line_height = lh;
            input.last_bounds = Some(bounds);
            input.scroll_x = scroll_x;
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette();
        let focused = self.focus_handle.is_focused(window);
        div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::escape))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .flex()
            .items_center()
            .w_full()
            .min_h(px(theme::size::CONTROL))
            .px(px(space::S2 + 2.0))
            .py(px(if self.multiline { space::S2 } else { 5.0 }))
            .rounded(px(radius::SM))
            .bg(p.field)
            .border_1()
            .border_color(if focused { p.focus } else { p.border })
            .font_family(theme::UI_FONT)
            .text_size(px(text::UI.size))
            .line_height(px(text::UI.line_height))
            .text_color(p.ink)
            .overflow_hidden()
            .child(TextCanvas { input: cx.entity().clone() })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    #[gpui::test]
    async fn text_input_editing_selection_clipboard_and_events(cx: &mut TestAppContext) {
        let events: Rc<RefCell<Vec<TextInputEvent>>> = Rc::new(RefCell::new(Vec::new()));
        let events_cb = events.clone();

        let window = cx
            .update(|cx| {
                theme::register_fonts(cx).unwrap();
                register_keybindings(cx);
                cx.open_window(Default::default(), |window, cx| {
                    let input = cx.new(|cx| TextInput::new("Search scripture", Theme::Light, cx));
                    cx.subscribe(&input, move |_entity, event: &TextInputEvent, _cx| {
                        events_cb.borrow_mut().push(event.clone());
                    })
                    .detach();
                    let focus = input.read(cx).focus_handle.clone();
                    focus.focus(window, cx);
                    input
                })
            })
            .await
            .unwrap();

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let input = window.root(&mut vcx).unwrap();

        // Insert text via EntityInputHandler.
        input.update_in(&mut vcx, |this, window, cx| {
            this.replace_text_in_range(None, "John 3:16", window, cx);
        });
        assert_eq!(input.read_with(&vcx, |t, _| t.value().to_string()), "John 3:16");

        // Backspace removes last grapheme.
        input.update_in(&mut vcx, |this, window, cx| {
            this.backspace(&Backspace, window, cx);
        });
        assert_eq!(input.read_with(&vcx, |t, _| t.value().to_string()), "John 3:1");

        // Select word left and copy/cut/paste.
        input.update_in(&mut vcx, |this, window, cx| {
            this.select_word_left(&SelectWordLeft, window, cx);
            this.copy(&Copy, window, cx);
            this.cut(&Cut, window, cx);
        });
        assert_eq!(input.read_with(&vcx, |t, _| t.value().to_string()), "John 3:");

        input.update_in(&mut vcx, |this, window, cx| {
            this.paste(&Paste, window, cx);
            this.replace_text_in_range(None, "6", window, cx);
        });
        assert_eq!(input.read_with(&vcx, |t, _| t.value().to_string()), "John 3:16");

        // Single-line submit & escape emit events.
        input.update_in(&mut vcx, |this, window, cx| {
            this.submit(&Submit, window, cx);
            this.escape(&Escape, window, cx);
        });

        let recorded = events.borrow();
        assert!(recorded.contains(&TextInputEvent::Submit("John 3:16".into())));
        assert!(recorded.contains(&TextInputEvent::Escape));
    }

    #[gpui::test]
    async fn text_input_ime_marking_and_multiline_newline(cx: &mut TestAppContext) {
        let window = cx
            .update(|cx| {
                theme::register_fonts(cx).unwrap();
                cx.open_window(Default::default(), |_, cx| {
                    cx.new(|cx| TextInput::new("Write a note", Theme::Sepia, cx).multiline(true))
                })
            })
            .await
            .unwrap();

        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let input = window.root(&mut vcx).unwrap();

        input.update_in(&mut vcx, |this, window, cx| {
            this.replace_and_mark_text_in_range(None, "Psalm", None, window, cx);
            assert!(this.marked_text_range(window, cx).is_some());
            this.unmark_text(window, cx);
            assert!(this.marked_text_range(window, cx).is_none());
            this.submit(&Submit, window, cx);
            this.replace_text_in_range(None, "23", window, cx);
        });
        assert_eq!(input.read_with(&vcx, |t, _| t.value().to_string()), "Psalm\n23");
    }
}
