//! GPUI Settings modal/page covering all seven desktop settings tabs in responsive Taffy Flexbox:
//! Reading, Appearance, Translations, Presentation, Shortcuts, Data, and About.

use std::rc::Rc;

use bible_core::library::{EntryKind, Library};
use bible_core::study::HighlightColor;
use gpui::{App, Context, Entity, FontWeight, IntoElement, KeyDownEvent, SharedString, div, prelude::*, px};

use crate::actions::{ExportKind, SettingsTab};
use crate::app::Settings;
use crate::gpui_ui::primitives::{Badge, Button, ButtonKind, ButtonSize, Divider, Keycap};
use crate::gpui_ui::text_input::TextInput;
use crate::gpui_ui::theme::{self, Accent, Palette, Theme, radius, space, text};
use crate::keymap;
use crate::presenter::{ParaphraseMode, StageTheme};
use crate::reader::layout::Mode;
use crate::stt::SttController;
use crate::stt::audio::AudioSourceMode;
use crate::stt::hardware;
use crate::stt::models::{self, SttModelId};
use crate::updater;

/// All seven tabs in display order.
pub const SETTINGS_TABS: [(SettingsTab, &str); 7] = [
    (SettingsTab::Reading, "Reading"),
    (SettingsTab::Appearance, "Appearance"),
    (SettingsTab::Translations, "Translations"),
    (SettingsTab::Presentation, "Presentation"),
    (SettingsTab::Shortcuts, "Shortcuts"),
    (SettingsTab::Data, "Data"),
    (SettingsTab::About, "About"),
];

/// Online API providers managed in Settings › Translations.
pub const API_PROVIDERS: [(&str, &str, &str); 4] = [
    ("youversion-api-key", "YouVersion App Key", "api.youversion.com · 1,200+ languages"),
    ("nlt-api-key", "NLT API Key", "api.nlt.to · New Living Translation"),
    ("esv-api-key", "ESV API Key", "api.esv.org · English Standard Version"),
    ("api-bible-key", "API.Bible Key", "scripture.api.bible · 2,500+ versions"),
];

/// Interactive events emitted from the Settings view to `BibleAppShell`.
#[derive(Debug, Clone)]
pub enum SettingsEvent {
    Close,
    SelectTab(SettingsTab),
    // Reading
    SetFontSize(f32),
    SetLineHeight(f32),
    SetMeasure(f32),
    SetMode(Mode),
    ToggleRedLetters,
    ToggleHeadings,
    ToggleVerseNumbers,
    ResetReading,
    // Appearance
    SetTheme(Theme),
    ToggleSystemTheme,
    SetAccent(Accent),
    SaveHighlightNames([String; 6]),
    ResetHighlightNames,
    ToggleSidebarAttached,
    ToggleToolbarTranslation,
    ToggleReduceMotion,
    ToggleFlashJumps,
    // Translations
    ActivateTranslation(String),
    ToggleParallelTranslation(String),
    RemoveTranslation(String),
    ImportTranslationFile,
    AddNetBible,
    SaveApiKey(&'static str, String),
    ClearApiKey(&'static str),
    RestoreBuiltinApiKey(&'static str),
    // Presentation & STT
    SetPresenterProjectorMode(bool),
    SetPresenterStageTheme(StageTheme),
    TogglePresenterNextPreview,
    SelectSttModel(SttModelId),
    DownloadSttModel(SttModelId),
    RemoveSttModel(SttModelId),
    SetAudioSourceMode(AudioSourceMode),
    SetAudioDevice(Option<String>),
    RefreshAudioDevices,
    ToggleSttAutoJump,
    ToggleSttAutoAdvance,
    SetParaphraseMode(ParaphraseMode),
    ToggleSermonAutoClean,
    // Shortcuts
    BeginCaptureShortcut(&'static str),
    CancelCaptureShortcut,
    AssignShortcut(&'static str, String),
    ResetShortcut(&'static str),
    ResetAllShortcuts,
    // Data
    ToggleExportInclude(usize),
    ExportStudy(ExportKind),
    ImportStudy,
    ToggleBackupAuto,
    SetBackupWeekly(bool),
    BackupNow,
    RevealDataDir,
    RequestEraseStudy,
    CancelEraseStudy,
    ConfirmEraseStudy,
    // About & Updates
    OpenReleaseNotes,
    CheckForUpdates,
    InstallUpdate,
    RetryUpdate,
}

pub type SettingsCallback = Rc<dyn Fn(SettingsEvent, &mut App)>;

/// Live UI state for the GPUI Settings view.
pub struct SettingsState {
    pub open: bool,
    pub tab: SettingsTab,
    pub capturing_shortcut: Option<&'static str>,
    pub confirm_erase: bool,
    pub highlight_inputs: Vec<Entity<TextInput>>,
    pub api_key_inputs: Vec<(&'static str, Entity<TextInput>)>,
}

impl SettingsState {
    pub fn new(theme: Theme, cx: &mut App) -> Self {
        let highlight_inputs = HighlightColor::ALL
            .iter()
            .map(|c| {
                let placeholder = format!("{} label…", c.name());
                cx.new(|cx| TextInput::new(placeholder, theme, cx))
            })
            .collect();
        let api_key_inputs = API_PROVIDERS
            .iter()
            .map(|&(key_name, label, _)| {
                let input = cx.new(|cx| TextInput::new(format!("Paste {label}…"), theme, cx));
                (key_name, input)
            })
            .collect();
        Self {
            open: false,
            tab: SettingsTab::Reading,
            capturing_shortcut: None,
            confirm_erase: false,
            highlight_inputs,
            api_key_inputs,
        }
    }

    pub fn set_theme(&self, theme: Theme, cx: &mut App) {
        for input in &self.highlight_inputs {
            input.update(cx, |i, cx| i.set_theme(theme, cx));
        }
        for (_, input) in &self.api_key_inputs {
            input.update(cx, |i, cx| i.set_theme(theme, cx));
        }
    }

    /// Opens Settings on `tab` and hydrates inputs from current persisted settings.
    pub fn open_tab(&mut self, tab: SettingsTab, settings: &Settings, cx: &mut App) {
        self.open = true;
        self.tab = tab;
        self.capturing_shortcut = None;
        self.confirm_erase = false;
        for (i, c) in HighlightColor::ALL.iter().enumerate() {
            let name = settings.highlight_name(*c);
            if let Some(input) = self.highlight_inputs.get(i) {
                input.update(cx, |inp, cx| inp.set_value(name, cx));
            }
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.capturing_shortcut = None;
        self.confirm_erase = false;
    }

    pub fn subscribe_inputs<V: 'static>(&self, cx: &mut Context<V>) -> Vec<gpui::Subscription> {
        let mut subs = Vec::new();
        for inp in &self.highlight_inputs {
            subs.push(cx.subscribe(inp, |_, _, _, cx| cx.notify()));
        }
        for (_, inp) in &self.api_key_inputs {
            subs.push(cx.subscribe(inp, |_, _, _, cx| cx.notify()));
        }
        subs
    }

    /// Renders the full Settings view inside the main window (responsive Flexbox).
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        cx: &App,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
        palette: &'static Palette,
        on_event: impl Fn(SettingsEvent, &mut App) + 'static,
    ) -> impl IntoElement {
        let cb: SettingsCallback = Rc::new(on_event);
        let theme = settings.theme;
        let is_dark = theme.is_dark();
        let cb_close = cb.clone();
        let cb_key = cb.clone();
        let capturing = self.capturing_shortcut;

        // Responsive sidebar/top tab navigation.
        let tab_rail = div()
            .w(px(200.0))
            .min_w(px(160.0))
            .flex_shrink_0()
            .p(px(space::S3))
            .rounded(px(radius::LG))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .flex()
            .flex_col()
            .gap(px(space::S1))
            .children(SETTINGS_TABS.into_iter().map(|(tab, label)| {
                let cb_t = cb.clone();
                let active = self.tab == tab;
                div()
                    .id(SharedString::from(format!("settings-tab-{label}")))
                    .px(px(space::S3))
                    .py(px(space::S2))
                    .rounded(px(radius::SM))
                    .cursor_pointer()
                    .bg(if active { palette.accent_soft } else { gpui::transparent_black() })
                    .hover(move |s| if active { s } else { s.bg(palette.hover_wash(is_dark)) })
                    .on_click(move |_, _, cx| cb_t(SettingsEvent::SelectTab(tab), cx))
                    .font_family(theme::UI_FONT)
                    .text_size(px(text::UI_STRONG.size))
                    .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                    .text_color(if active { palette.accent } else { palette.ink })
                    .child(label)
            }));

        let pane_body = match self.tab {
            SettingsTab::Reading => self.render_reading(settings, palette, cb.clone()).into_any_element(),
            SettingsTab::Appearance => {
                self.render_appearance(settings, palette, cb.clone()).into_any_element()
            }
            SettingsTab::Translations => {
                self.render_translations(cx, library, settings, palette, cb.clone()).into_any_element()
            }
            SettingsTab::Presentation => {
                self.render_presentation(library, settings, stt, palette, cb.clone()).into_any_element()
            }
            SettingsTab::Shortcuts => self.render_shortcuts(settings, palette, cb.clone()).into_any_element(),
            SettingsTab::Data => self.render_data(library, settings, palette, cb.clone()).into_any_element(),
            SettingsTab::About => self.render_about(settings, palette, cb.clone()).into_any_element(),
        };

        div()
            .id("settings-view-root")
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(palette.paper)
            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                if let Some(id) = capturing {
                    cx.stop_propagation();
                    if ev.keystroke.key == "escape" {
                        cb_key(SettingsEvent::CancelCaptureShortcut, cx);
                    } else if let Some(spec) = keystroke_to_spec(&ev.keystroke) {
                        cb_key(SettingsEvent::AssignShortcut(id, spec), cx);
                    }
                }
            })
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .px(px(space::S6))
                    .py(px(space::S4))
                    .border_b_1()
                    .border_color(palette.border)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(space::S2))
                    .child(
                        div()
                            .font_family(theme::READING_FONT)
                            .text_size(px(text::HEADING.size))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.ink)
                            .child("Settings"),
                    )
                    .child(
                        Button::new("settings-done", "Done", theme)
                            .kind(ButtonKind::Primary)
                            .size(ButtonSize::Compact)
                            .on_click(move |_, _, cx| cb_close(SettingsEvent::Close, cx)),
                    ),
            )
            .child(
                div()
                    .id("settings-scroll-container")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(space::S6))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_start()
                    .gap(px(space::S6))
                    .child(tab_rail)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(300.0))
                            .max_w(px(720.0))
                            .flex()
                            .flex_col()
                            .gap(px(space::S4))
                            .child(pane_body),
                    ),
            )
    }

    fn render_reading(
        &self,
        settings: &Settings,
        palette: &'static Palette,
        cb: SettingsCallback,
    ) -> impl IntoElement {
        let theme = settings.theme;
        let typo = &settings.typo;
        let cb_dec = cb.clone();
        let cb_inc = cb.clone();
        let cb_reset = cb.clone();
        let cb_para = cb.clone();
        let cb_vpl = cb.clone();
        let cb_red = cb.clone();
        let cb_head = cb.clone();
        let cb_vnum = cb.clone();
        let cur_size = typo.size;

        settings_card(
            "Reading & Typography",
            "Customize how chapters typeset in the reader.",
            palette,
            div()
                .flex()
                .flex_col()
                .gap(px(space::S3))
                .child(setting_row(
                    "Font Size",
                    format!("{:.0} pt (Literata)", typo.size),
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(space::S1))
                        .child(
                            Button::new("set-fs-dec", "A−", theme)
                                .kind(ButtonKind::Secondary)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| {
                                    cb_dec(SettingsEvent::SetFontSize((cur_size - 1.0).max(14.0)), cx)
                                }),
                        )
                        .child(
                            Button::new("set-fs-inc", "A+", theme)
                                .kind(ButtonKind::Secondary)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| {
                                    cb_inc(SettingsEvent::SetFontSize((cur_size + 1.0).min(32.0)), cx)
                                }),
                        )
                        .child(
                            Button::new("set-fs-reset", "Reset", theme)
                                .kind(ButtonKind::Ghost)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_reset(SettingsEvent::ResetReading, cx)),
                        ),
                    palette,
                ))
                .child(Divider::horizontal(palette))
                .child(setting_row(
                    "Line Spacing",
                    format!("{:.2}×", typo.line_height),
                    div().flex().flex_row().flex_wrap().gap(px(space::S1)).children(
                        [(1.5, "Compact"), (1.65, "Standard"), (1.85, "Relaxed")].into_iter().map(
                            |(val, lbl)| {
                                let cb_lh = cb.clone();
                                let active = (typo.line_height - val).abs() < 0.08;
                                Button::new(SharedString::from(format!("set-lh-{lbl}")), lbl, theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(active)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_lh(SettingsEvent::SetLineHeight(val), cx))
                            },
                        ),
                    ),
                    palette,
                ))
                .child(Divider::horizontal(palette))
                .child(setting_row(
                    "Line Width (Measure)",
                    format!("{:.0} em", typo.measure),
                    div().flex().flex_row().flex_wrap().gap(px(space::S1)).children(
                        [(28.0, "Narrow"), (32.0, "Standard"), (38.0, "Wide")].into_iter().map(
                            |(val, lbl)| {
                                let cb_m = cb.clone();
                                let active = (typo.measure - val).abs() < 2.0;
                                Button::new(SharedString::from(format!("set-meas-{lbl}")), lbl, theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(active)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_m(SettingsEvent::SetMeasure(val), cx))
                            },
                        ),
                    ),
                    palette,
                ))
                .child(Divider::horizontal(palette))
                .child(setting_row(
                    "Layout Mode",
                    "Flow verses in paragraphs or start each verse on its own line.",
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(space::S1))
                        .child(
                            Button::new("set-mode-para", "Paragraph", theme)
                                .kind(ButtonKind::Ghost)
                                .selected(typo.mode == Mode::Paragraph)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| {
                                    cb_para(SettingsEvent::SetMode(Mode::Paragraph), cx)
                                }),
                        )
                        .child(
                            Button::new("set-mode-vpl", "Verse per Line", theme)
                                .kind(ButtonKind::Ghost)
                                .selected(typo.mode == Mode::VersePerLine)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| {
                                    cb_vpl(SettingsEvent::SetMode(Mode::VersePerLine), cx)
                                }),
                        ),
                    palette,
                ))
                .child(Divider::horizontal(palette))
                .child(toggle_row(
                    "Red Letters",
                    "Show words of Christ in rubric red when supported by the translation.",
                    typo.red_letters,
                    "set-red",
                    theme,
                    palette,
                    move |cx| cb_red(SettingsEvent::ToggleRedLetters, cx),
                ))
                .child(toggle_row(
                    "Section Headings",
                    "Display editorial section titles between passages.",
                    typo.headings,
                    "set-head",
                    theme,
                    palette,
                    move |cx| cb_head(SettingsEvent::ToggleHeadings, cx),
                ))
                .child(toggle_row(
                    "Verse Numbers",
                    "Show superscript or margin verse numerals.",
                    typo.verse_numbers,
                    "set-vnum",
                    theme,
                    palette,
                    move |cx| cb_vnum(SettingsEvent::ToggleVerseNumbers, cx),
                )),
        )
    }

    fn render_appearance(
        &self,
        settings: &Settings,
        palette: &'static Palette,
        cb: SettingsCallback,
    ) -> impl IntoElement {
        let theme = settings.theme;
        let cb_sys = cb.clone();
        let cb_att = cb.clone();
        let cb_tb = cb.clone();
        let cb_rm = cb.clone();
        let cb_fl = cb.clone();
        let cb_save_hl = cb.clone();
        let cb_reset_hl = cb.clone();
        let hl_inputs = self.highlight_inputs.clone();

        div()
            .flex()
            .flex_col()
            .gap(px(space::S4))
            .child(settings_card(
                "Theme & Accent",
                "Choose paper tone, system matching, and accent color.",
                palette,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .child(setting_row(
                        "Color Theme",
                        "Light paper, warm Sepia, or low-glare Dark.",
                        div().flex().flex_row().flex_wrap().gap(px(space::S1)).children(
                            Theme::ALL.into_iter().map(|t| {
                                let cb_t = cb.clone();
                                Button::new(
                                    SharedString::from(format!("set-th-{}", t.label())),
                                    t.label(),
                                    theme,
                                )
                                .kind(ButtonKind::Ghost)
                                .selected(settings.theme == t && !settings.theme_system)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_t(SettingsEvent::SetTheme(t), cx))
                            }),
                        ),
                        palette,
                    ))
                    .child(toggle_row(
                        "Follow System Appearance",
                        "Match macOS/Windows light and dark mode automatically.",
                        settings.theme_system,
                        "set-sys-theme",
                        theme,
                        palette,
                        move |cx| cb_sys(SettingsEvent::ToggleSystemTheme, cx),
                    ))
                    .child(Divider::horizontal(palette))
                    .child(setting_row(
                        "Accent Swatch",
                        "Used for links, active controls, and badges.",
                        div().flex().flex_row().flex_wrap().gap(px(space::S2)).children(
                            Accent::ALL.into_iter().map(|acc| {
                                let cb_a = cb.clone();
                                let active = settings.accent == acc;
                                let sw = theme::accent_swatch(acc);
                                div()
                                    .id(SharedString::from(format!("set-acc-{acc:?}")))
                                    .px(px(space::S2))
                                    .py(px(space::S1))
                                    .rounded(px(radius::PILL))
                                    .cursor_pointer()
                                    .bg(if active { palette.accent_soft } else { palette.fill })
                                    .border_1()
                                    .border_color(if active { palette.accent } else { palette.border })
                                    .on_click(move |_, _, cx| cb_a(SettingsEvent::SetAccent(acc), cx))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::S1 + 2.0))
                                    .child(div().w(px(12.0)).h(px(12.0)).rounded(px(radius::PILL)).bg(sw))
                                    .child(
                                        div()
                                            .font_family(theme::UI_FONT)
                                            .text_size(px(text::SMALL.size))
                                            .text_color(palette.ink)
                                            .child(acc.label()),
                                    )
                            }),
                        ),
                        palette,
                    )),
            ))
            .child(settings_card(
                "Highlight Labels",
                "Give each of the six highlight colors a personal study meaning.",
                palette,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S2))
                    .children(HighlightColor::ALL.into_iter().enumerate().map(|(i, c)| {
                        let sw = palette.highlight(c);
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::S2))
                            .child(div().w(px(16.0)).h(px(16.0)).rounded(px(radius::PILL)).bg(sw))
                            .when_some(self.highlight_inputs.get(i).cloned(), |this, inp| {
                                this.child(div().flex_1().child(inp))
                            })
                    }))
                    .child(
                        div()
                            .pt(px(space::S1))
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(space::S2))
                            .child(
                                Button::new("set-hl-reset", "Reset Names", theme)
                                    .kind(ButtonKind::Ghost)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        cb_reset_hl(SettingsEvent::ResetHighlightNames, cx)
                                    }),
                            )
                            .child(
                                Button::new("set-hl-save", "Save Labels", theme)
                                    .kind(ButtonKind::Primary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        let names: [String; 6] = std::array::from_fn(|i| {
                                            hl_inputs
                                                .get(i)
                                                .map(|inp| inp.read(cx).value().to_string())
                                                .unwrap_or_default()
                                        });
                                        cb_save_hl(SettingsEvent::SaveHighlightNames(names), cx);
                                    }),
                            ),
                    ),
            ))
            .child(settings_card(
                "Chrome & Motion",
                "Adjust sidebar style, toolbar controls, and animation behavior.",
                palette,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S2))
                    .child(toggle_row(
                        "Edge-Attached Sidebar",
                        "Dock the sidebar flush to the window edge instead of floating.",
                        settings.sidebar_attached,
                        "set-sb-att",
                        theme,
                        palette,
                        move |cx| cb_att(SettingsEvent::ToggleSidebarAttached, cx),
                    ))
                    .child(toggle_row(
                        "Show Translation Picker in Toolbar",
                        "Display the active translation pill in the top bar.",
                        settings.toolbar_translation,
                        "set-tb-tr",
                        theme,
                        palette,
                        move |cx| cb_tb(SettingsEvent::ToggleToolbarTranslation, cx),
                    ))
                    .child(toggle_row(
                        "Reduce Motion",
                        "Disable spring roll animations in the reader and presenter stage.",
                        settings.reduce_motion,
                        "set-rm",
                        theme,
                        palette,
                        move |cx| cb_rm(SettingsEvent::ToggleReduceMotion, cx),
                    ))
                    .child(toggle_row(
                        "Flash Verse on Jump",
                        "Briefly illuminate target verses after jumping from search or bookmarks.",
                        settings.flash_jumps,
                        "set-flash",
                        theme,
                        palette,
                        move |cx| cb_fl(SettingsEvent::ToggleFlashJumps, cx),
                    )),
            ))
    }

    fn render_translations(
        &self,
        _cx: &App,
        library: &Library,
        settings: &Settings,
        palette: &'static Palette,
        cb: SettingsCallback,
    ) -> impl IntoElement {
        let theme = settings.theme;
        let cb_imp = cb.clone();
        let cb_net = cb.clone();

        div()
            .flex()
            .flex_col()
            .gap(px(space::S4))
            .child(settings_card(
                "Installed Translations",
                "Manage bundled public-domain texts, imported USFM/OSIS/Zefania/SWORD files, and online editions.",
                palette,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S2))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(space::S2))
                            .child(
                                Button::new("set-tr-import", "Import Bible File…", theme)
                                    .kind(ButtonKind::Primary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_imp(SettingsEvent::ImportTranslationFile, cx)),
                            )
                            .child(
                                Button::new("set-tr-net", "+ Add Free NET Bible", theme)
                                    .kind(ButtonKind::Secondary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_net(SettingsEvent::AddNetBible, cx)),
                            ),
                    )
                    .child(Divider::horizontal(palette))
                    .children(library.entries().iter().map(|entry| {
                        let id = entry.meta.id.clone();
                        let id_a = id.clone();
                        let id_p = id.clone();
                        let id_r = id.clone();
                        let cb_a = cb.clone();
                        let cb_p = cb.clone();
                        let cb_r = cb.clone();
                        let is_active = id == settings.translation;
                        let is_par = settings.parallel.contains(&id);
                        let removable = !matches!(entry.kind, EntryKind::Bundled(_));
                        let kind = match entry.kind {
                            EntryKind::Bundled(_) => "Bundled",
                            EntryKind::Imported(_) => "Imported",
                            EntryKind::Online(_) => "Online",
                        };
                        div()
                            .py(px(space::S1 + 2.0))
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(space::S2))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::S2))
                                    .child(Badge::subtle(entry.meta.abbrev.clone(), palette))
                                    .child(
                                        div()
                                            .font_family(theme::UI_FONT)
                                            .text_size(px(text::UI_STRONG.size))
                                            .text_color(palette.ink)
                                            .child(entry.meta.name.clone()),
                                    )
                                    .child(Badge::subtle(kind, palette)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::S1))
                                    .when(is_active, |this| this.child(Badge::accent("Active", palette)))
                                    .when(!is_active, |this| {
                                        this.child(
                                            Button::new(
                                                SharedString::from(format!("set-tr-use-{id}")),
                                                "Use",
                                                theme,
                                            )
                                            .kind(ButtonKind::Secondary)
                                            .size(ButtonSize::Compact)
                                            .on_click(move |_, _, cx| {
                                                cb_a(SettingsEvent::ActivateTranslation(id_a.clone()), cx)
                                            }),
                                        )
                                        .child(
                                            Button::new(
                                                SharedString::from(format!("set-tr-par-{id}")),
                                                if is_par { "✓ Parallel" } else { "+ Parallel" },
                                                theme,
                                            )
                                            .kind(ButtonKind::Ghost)
                                            .selected(is_par)
                                            .size(ButtonSize::Compact)
                                            .on_click(move |_, _, cx| {
                                                cb_p(
                                                    SettingsEvent::ToggleParallelTranslation(id_p.clone()),
                                                    cx,
                                                )
                                            }),
                                        )
                                    })
                                    .when(removable, |this| {
                                        this.child(
                                            Button::new(
                                                SharedString::from(format!("set-tr-rem-{id}")),
                                                "Remove",
                                                theme,
                                            )
                                            .kind(ButtonKind::Danger)
                                            .size(ButtonSize::Compact)
                                            .on_click(move |_, _, cx| {
                                                cb_r(SettingsEvent::RemoveTranslation(id_r.clone()), cx)
                                            }),
                                        )
                                    }),
                            )
                    })),
            ))
            .child(settings_card(
                "Online Bible API Keys",
                "Keys are stored in your OS keychain — never in plain-text config files.",
                palette,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .children(API_PROVIDERS.into_iter().enumerate().map(|(i, (key_name, title, desc))| {
                        let has_key = library.api_key(key_name).is_some();
                        let input = self.api_key_inputs.get(i).map(|(_, e)| e.clone());
                        let input_save = input.clone();
                        let cb_save = cb.clone();
                        let cb_clear = cb.clone();
                        let cb_restore = cb.clone();
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(space::S1 + 2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .font_family(theme::UI_FONT)
                                                    .text_size(px(text::UI_STRONG.size))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.ink)
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .font_family(theme::UI_FONT)
                                                    .text_size(px(text::SMALL.size))
                                                    .text_color(palette.ink_2)
                                                    .child(desc),
                                            ),
                                    )
                                    .child(if has_key {
                                        Badge::accent("Key Saved", palette)
                                    } else {
                                        Badge::subtle("Not Configured", palette)
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(space::S1 + 2.0))
                                    .when_some(input, |this, inp| {
                                        this.child(div().flex_1().min_w(px(180.0)).child(inp))
                                    })
                                    .child(
                                        Button::new(
                                            SharedString::from(format!("api-save-{key_name}")),
                                            "Save Key",
                                            theme,
                                        )
                                        .kind(ButtonKind::Secondary)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| {
                                            if let Some(inp) = &input_save {
                                                let val = inp.read(cx).value().trim().to_string();
                                                if !val.is_empty() {
                                                    cb_save(SettingsEvent::SaveApiKey(key_name, val), cx);
                                                }
                                            }
                                        }),
                                    )
                                    .when(has_key, |this| {
                                        this.child(
                                            Button::new(
                                                SharedString::from(format!("api-clear-{key_name}")),
                                                "Clear",
                                                theme,
                                            )
                                            .kind(ButtonKind::Ghost)
                                            .size(ButtonSize::Compact)
                                            .on_click(move |_, _, cx| {
                                                cb_clear(SettingsEvent::ClearApiKey(key_name), cx)
                                            }),
                                        )
                                    })
                                    .when(key_name == "youversion-api-key", |this| {
                                        this.child(
                                            Button::new("api-restore-yv", "Restore Built-in", theme)
                                                .kind(ButtonKind::Ghost)
                                                .size(ButtonSize::Compact)
                                                .on_click(move |_, _, cx| {
                                                    cb_restore(
                                                        SettingsEvent::RestoreBuiltinApiKey(key_name),
                                                        cx,
                                                    )
                                                }),
                                        )
                                    }),
                            )
                    })),
            ))
    }

    fn render_presentation(
        &self,
        library: &Library,
        settings: &Settings,
        stt: &mut SttController,
        palette: &'static Palette,
        cb: SettingsCallback,
    ) -> impl IntoElement {
        let theme = settings.theme;
        let hw = hardware::recommendation();
        let available = hardware::recent_available_mib();
        let recommended = if hardware::fits(hw.model, available) {
            Some(hw.model)
        } else {
            SttModelId::ALL.into_iter().rev().find(|&m| hardware::fits(m, available))
        };
        let guidance = match recommended {
            Some(m) => format!(
                "{} · Recommended for offline transcription · {}. If memory is low at startup, the app tries a smaller installed model.",
                hw.computer_summary,
                m.short_label()
            ),
            None => hardware::LOW_MEMORY.to_owned(),
        };
        let devices = stt.input_devices().to_vec();
        let cb_dual = cb.clone();
        let cb_single = cb.clone();
        let cb_next = cb.clone();
        let cb_aj = cb.clone();
        let cb_aa = cb.clone();
        let cb_clean = cb.clone();
        let cb_ref_dev = cb.clone();
        let cb_def_dev = cb.clone();

        div()
            .flex()
            .flex_col()
            .gap(px(space::S4))
            .child(settings_card(
                "Stage Defaults",
                "Control how Presentation Mode launches and looks on projectors.",
                palette,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .child(setting_row(
                        "Default Launch Mode",
                        "Choose Dual-Screen Operator Desk + Projector or Single-Screen Stage.",
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(space::S1))
                            .child(
                                Button::new("set-pres-dual", "Dual-Screen Projector", theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(settings.presenter_projector_mode)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        cb_dual(SettingsEvent::SetPresenterProjectorMode(true), cx)
                                    }),
                            )
                            .child(
                                Button::new("set-pres-single", "Single-Screen Stage", theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(!settings.presenter_projector_mode)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        cb_single(SettingsEvent::SetPresenterProjectorMode(false), cx)
                                    }),
                            ),
                        palette,
                    ))
                    .child(setting_row(
                        "Stage Theme",
                        "Default background and ink contrast on stage.",
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(space::S1))
                            .children(StageTheme::ALL.into_iter().map(|st| {
                                let cb_st = cb.clone();
                                Button::new(SharedString::from(format!("set-st-{}", st.label())), st.label(), theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(settings.presenter_stage_theme == st)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        cb_st(SettingsEvent::SetPresenterStageTheme(st), cx)
                                    })
                            })),
                        palette,
                    ))
                    .child(toggle_row(
                        "Show Prev / Next Focus Wheel",
                        "Display softly faded previous and next verses around the active verse.",
                        settings.presenter_show_next_preview,
                        "set-pres-wheel",
                        theme,
                        palette,
                        move |cx| cb_next(SettingsEvent::TogglePresenterNextPreview, cx),
                    )),
            ))
            .child(settings_card(
                "Local Voice Recognition (ONNX STT)",
                guidance,
                palette,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .when_some(stt.download.as_ref(), |this, dl| {
                        this.child(
                            div()
                                .p(px(space::S2 + 2.0))
                                .rounded(px(radius::SM))
                                .bg(palette.accent_soft)
                                .font_family(theme::UI_FONT)
                                .text_size(px(text::SMALL.size))
                                .text_color(palette.accent)
                                .child(format!("Downloading {}: {}", dl.model.tier_label(), dl.summary())),
                        )
                    })
                    .children(SttModelId::ALL.into_iter().rev().map(|m| {
                        let fits = hardware::fits(m, available);
                        let installed = models::is_installed(library.data_dir(), m);
                        let selected = settings.stt_model == m;
                        let downloading = stt.is_downloading(m);
                        let cb_sel = cb.clone();
                        let cb_dl = cb.clone();
                        let cb_rem = cb.clone();
                        div()
                            .py(px(space::S1 + 2.0))
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(space::S2))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(space::S2))
                                            .child(
                                                div()
                                                    .font_family(theme::UI_FONT)
                                                    .text_size(px(text::UI_STRONG.size))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.ink)
                                                    .child(m.short_label()),
                                            )
                                            .when(Some(m) == recommended, |this| {
                                                this.child(Badge::accent("Recommended", palette))
                                            })
                                            .when(installed, |this| {
                                                this.child(Badge::subtle("Installed", palette))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .font_family(theme::UI_FONT)
                                            .text_size(px(text::SMALL.size))
                                            .text_color(palette.ink_2)
                                            .child(m.description())
                                            .when(!fits, |row| row.child(format!(" · Needs {} MiB available to start", hardware::budget_mib(m)))),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(space::S1))
                                    .when(installed, |this| {
                                        this.child(
                                            Button::new(
                                                SharedString::from(format!("stt-use-{m:?}")),
                                                if selected { "Preferred" } else { "Select" },
                                                theme,
                                            )
                                            .kind(ButtonKind::Ghost)
                                            .selected(selected)
                                            .disabled(!fits)
                                            .size(ButtonSize::Compact)
                                            .on_click(move |_, _, cx| {
                                                cb_sel(SettingsEvent::SelectSttModel(m), cx)
                                            }),
                                        )
                                        .child(
                                            Button::new(
                                                SharedString::from(format!("stt-rem-{m:?}")),
                                                "Remove",
                                                theme,
                                            )
                                            .kind(ButtonKind::Danger)
                                            .size(ButtonSize::Compact)
                                            .on_click(move |_, _, cx| {
                                                cb_rem(SettingsEvent::RemoveSttModel(m), cx)
                                            }),
                                        )
                                    })
                                    .when(!installed, |this| {
                                        this.child(
                                            Button::new(
                                                SharedString::from(format!("stt-dl-{m:?}")),
                                                if downloading { "Downloading…" } else { "Download" },
                                                theme,
                                            )
                                            .kind(ButtonKind::Primary)
                                            .size(ButtonSize::Compact)
                                            .disabled(downloading)
                                            .on_click(move |_, _, cx| {
                                                cb_dl(SettingsEvent::DownloadSttModel(m), cx)
                                            }),
                                        )
                                    }),
                            )
                    }))
                    .child(Divider::horizontal(palette))
                    .child(setting_row(
                        "Audio Source",
                        "Listen to a microphone, system audio, or both in Call Mix mode.",
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(space::S1))
                            .children(AudioSourceMode::ALL.into_iter().map(|mode| {
                                let cb_m = cb.clone();
                                Button::new(SharedString::from(format!("stt-src-{mode:?}")), mode.short_label(), theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(settings.stt_source_mode == mode)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        cb_m(SettingsEvent::SetAudioSourceMode(mode), cx)
                                    })
                            })),
                        palette,
                    ))
                    .child(setting_row(
                        "Input Device",
                        settings.stt_device.as_deref().unwrap_or("System Default").to_string(),
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(space::S1))
                            .child(
                                Button::new("stt-dev-default", "System Default", theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(settings.stt_device.is_none())
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_def_dev(SettingsEvent::SetAudioDevice(None), cx)),
                            )
                            .children(devices.into_iter().take(4).enumerate().map(|(i, dev)| {
                                let cb_d = cb.clone();
                                let active = settings.stt_device.as_deref() == Some(dev.as_str());
                                let dev_cl = dev.clone();
                                Button::new(SharedString::from(format!("stt-dev-{i}")), dev, theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(active)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        cb_d(SettingsEvent::SetAudioDevice(Some(dev_cl.clone())), cx)
                                    })
                            }))
                            .child(
                                Button::new("stt-dev-refresh", "Refresh", theme)
                                    .kind(ButtonKind::Secondary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_ref_dev(SettingsEvent::RefreshAudioDevices, cx)),
                            ),
                        palette,
                    ))
                    .child(Divider::horizontal(palette))
                    .child(toggle_row(
                        "Auto-Jump on Spoken Reference",
                        "Immediately project high-confidence spoken book/chapter/verse references.",
                        settings.stt_auto_jump,
                        "set-stt-aj",
                        theme,
                        palette,
                        move |cx| cb_aj(SettingsEvent::ToggleSttAutoJump, cx),
                    ))
                    .child(toggle_row(
                        "Anticipatory Auto-Advance",
                        "Advance smoothly to the next verse as the speaker finishes reading.",
                        settings.stt_auto_advance,
                        "set-stt-aa",
                        theme,
                        palette,
                        move |cx| cb_aa(SettingsEvent::ToggleSttAutoAdvance, cx),
                    ))
                    .child(setting_row(
                        "Paraphrase Verification",
                        settings.stt_paraphrase_mode.description(),
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(space::S1))
                            .children(ParaphraseMode::ALL.into_iter().map(|pm| {
                                let cb_pm = cb.clone();
                                Button::new(SharedString::from(format!("stt-pm-{pm:?}")), pm.label(), theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(settings.stt_paraphrase_mode == pm)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_pm(SettingsEvent::SetParaphraseMode(pm), cx))
                            })),
                        palette,
                    ))
                    .child(toggle_row(
                        "Auto-Clean Transcribe Sermons",
                        "Run high-accuracy offline batch transcription automatically after stopping a recording.",
                        settings.sermon_auto_clean_transcribe,
                        "set-serm-clean",
                        theme,
                        palette,
                        move |cx| cb_clean(SettingsEvent::ToggleSermonAutoClean, cx),
                    )),
            ))
    }

    fn render_shortcuts(
        &self,
        settings: &Settings,
        palette: &'static Palette,
        cb: SettingsCallback,
    ) -> impl IntoElement {
        let theme = settings.theme;
        let cb_reset_all = cb.clone();

        div()
            .flex()
            .flex_col()
            .gap(px(space::S4))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::SMALL.size))
                            .text_color(palette.ink_2)
                            .child(if self.capturing_shortcut.is_some() {
                                "Press any key combination now (Esc to cancel)…"
                            } else {
                                "Click Rebind on any customizable action to assign a new shortcut."
                            }),
                    )
                    .when(!settings.shortcuts.is_empty(), |this| {
                        this.child(
                            Button::new("set-sc-reset-all", "Reset All Defaults", theme)
                                .kind(ButtonKind::Secondary)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_reset_all(SettingsEvent::ResetAllShortcuts, cx)),
                        )
                    }),
            )
            .children(keymap::GROUPS.into_iter().map(|group| {
                settings_card(
                    group,
                    "",
                    palette,
                    div().flex().flex_col().gap(px(space::S2)).children(
                        keymap::ALL.iter().filter(|s| s.group == group).map(|sc| {
                            let caps = keymap::keycaps(sc, &settings.shortcuts);
                            let customizable = sc.default.is_some();
                            let overridden = settings.shortcuts.contains_key(sc.id);
                            let capturing_this = self.capturing_shortcut == Some(sc.id);
                            let cb_cap = cb.clone();
                            let cb_res = cb.clone();
                            let id = sc.id;
                            div()
                                .py(px(space::S1))
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(space::S2))
                                .child(
                                    div()
                                        .font_family(theme::UI_FONT)
                                        .text_size(px(text::UI.size))
                                        .text_color(palette.ink)
                                        .child(sc.label),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(space::S1))
                                        .children(caps.into_iter().map(|cap| Keycap::new(cap, palette)))
                                        .when(customizable, |this| {
                                            this.child(
                                                Button::new(
                                                    SharedString::from(format!("sc-cap-{id}")),
                                                    if capturing_this { "Press keys…" } else { "Rebind" },
                                                    theme,
                                                )
                                                .kind(if capturing_this {
                                                    ButtonKind::Primary
                                                } else {
                                                    ButtonKind::Ghost
                                                })
                                                .size(ButtonSize::Compact)
                                                .on_click(
                                                    move |_, _, cx| {
                                                        cb_cap(SettingsEvent::BeginCaptureShortcut(id), cx)
                                                    },
                                                ),
                                            )
                                        })
                                        .when(overridden, |this| {
                                            this.child(
                                                Button::new(
                                                    SharedString::from(format!("sc-res-{id}")),
                                                    "Reset",
                                                    theme,
                                                )
                                                .kind(ButtonKind::Ghost)
                                                .size(ButtonSize::Compact)
                                                .on_click(
                                                    move |_, _, cx| {
                                                        cb_res(SettingsEvent::ResetShortcut(id), cx)
                                                    },
                                                ),
                                            )
                                        }),
                                )
                        }),
                    ),
                )
            }))
    }

    fn render_data(
        &self,
        library: &Library,
        settings: &Settings,
        palette: &'static Palette,
        cb: SettingsCallback,
    ) -> impl IntoElement {
        let theme = settings.theme;
        let cb_json = cb.clone();
        let cb_md = cb.clone();
        let cb_imp = cb.clone();
        let cb_bauto = cb.clone();
        let cb_daily = cb.clone();
        let cb_weekly = cb.clone();
        let cb_bnow = cb.clone();
        let cb_rev = cb.clone();
        let cb_req_erase = cb.clone();
        let cb_cancel_erase = cb.clone();
        let cb_confirm_erase = cb.clone();

        div()
            .flex()
            .flex_col()
            .gap(px(space::S4))
            .child(settings_card(
                "Export & Import Study Data",
                "Highlights, notes, bookmarks, and reading history stay local in SQLite.",
                palette,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .child(div().flex().flex_row().flex_wrap().gap(px(space::S1 + 2.0)).children(
                        ["Highlights", "Notes", "Bookmarks", "History"].into_iter().enumerate().map(
                            |(i, lbl)| {
                                let cb_t = cb.clone();
                                let on = settings.export_include.get(i).copied().unwrap_or(false);
                                Button::new(
                                    SharedString::from(format!("set-exp-inc-{i}")),
                                    if on { format!("✓ {lbl}") } else { lbl.to_string() },
                                    theme,
                                )
                                .kind(ButtonKind::Ghost)
                                .selected(on)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_t(SettingsEvent::ToggleExportInclude(i), cx))
                            },
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(space::S2))
                            .child(
                                Button::new("set-exp-json", "Export JSON…", theme)
                                    .kind(ButtonKind::Primary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        cb_json(SettingsEvent::ExportStudy(ExportKind::Json), cx)
                                    }),
                            )
                            .child(
                                Button::new("set-exp-md", "Export Markdown…", theme)
                                    .kind(ButtonKind::Secondary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        cb_md(SettingsEvent::ExportStudy(ExportKind::Markdown), cx)
                                    }),
                            )
                            .child(
                                Button::new("set-imp-json", "Import Backup JSON…", theme)
                                    .kind(ButtonKind::Secondary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_imp(SettingsEvent::ImportStudy, cx)),
                            ),
                    ),
            ))
            .child(settings_card(
                "Automatic Backups & Folder",
                format!("Data folder: {}", library.data_dir().display()),
                palette,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .child(toggle_row(
                        "Automatic Backups",
                        "Keep up to 10 rotating JSON snapshots in your local backups folder.",
                        settings.backup_auto,
                        "set-bk-auto",
                        theme,
                        palette,
                        move |cx| cb_bauto(SettingsEvent::ToggleBackupAuto, cx),
                    ))
                    .child(setting_row(
                        "Backup Cadence",
                        "How often automatic snapshots are written.",
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(space::S1))
                            .child(
                                Button::new("set-bk-daily", "Daily", theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(!settings.backup_weekly)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        cb_daily(SettingsEvent::SetBackupWeekly(false), cx)
                                    }),
                            )
                            .child(
                                Button::new("set-bk-weekly", "Weekly", theme)
                                    .kind(ButtonKind::Ghost)
                                    .selected(settings.backup_weekly)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| {
                                        cb_weekly(SettingsEvent::SetBackupWeekly(true), cx)
                                    }),
                            ),
                        palette,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(space::S2))
                            .child(
                                Button::new("set-bk-now", "Back Up Now", theme)
                                    .kind(ButtonKind::Secondary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_bnow(SettingsEvent::BackupNow, cx)),
                            )
                            .child(
                                Button::new("set-reveal-dir", "Reveal Data Folder", theme)
                                    .kind(ButtonKind::Ghost)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_rev(SettingsEvent::RevealDataDir, cx)),
                            ),
                    ),
            ))
            .child(settings_card(
                "Reset Study Data",
                "Creates a backup snapshot first, then clears all highlights, notes, bookmarks, and history.",
                palette,
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(space::S2))
                    .when(!self.confirm_erase, |this| {
                        this.child(
                            Button::new("set-erase-req", "Erase Study Data…", theme)
                                .kind(ButtonKind::Danger)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| cb_req_erase(SettingsEvent::RequestEraseStudy, cx)),
                        )
                    })
                    .when(self.confirm_erase, |this| {
                        this.child(
                            Button::new("set-erase-cancel", "Cancel", theme)
                                .kind(ButtonKind::Ghost)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| {
                                    cb_cancel_erase(SettingsEvent::CancelEraseStudy, cx)
                                }),
                        )
                        .child(
                            Button::new("set-erase-confirm", "Confirm Erase All", theme)
                                .kind(ButtonKind::Danger)
                                .size(ButtonSize::Compact)
                                .on_click(move |_, _, cx| {
                                    cb_confirm_erase(SettingsEvent::ConfirmEraseStudy, cx)
                                }),
                        )
                    }),
            ))
    }

    fn render_about(
        &self,
        settings: &Settings,
        palette: &'static Palette,
        cb: SettingsCallback,
    ) -> impl IntoElement {
        let theme = settings.theme;
        let status = updater::status();
        let cb_rel = cb.clone();
        let cb_chk = cb.clone();
        let cb_inst = cb.clone();
        let cb_retry = cb.clone();

        let status_label = match &status {
            updater::Status::Idle => "Automatic daily update checks enabled.".to_string(),
            updater::Status::Checking => "Checking for updates…".to_string(),
            updater::Status::UpToDate => format!("Hephzibah Bible {} is up to date.", updater::CURRENT),
            updater::Status::Available { version } => format!("Version {version} is ready to install."),
            updater::Status::Downloading { version, progress } => {
                let total = progress.total().max(1);
                let pct = ((progress.done() as f64 / total as f64) * 100.0).round();
                format!("Downloading {version} ({pct:.0}%)…")
            }
            updater::Status::Installing { version } => format!("Installing {version}…"),
            updater::Status::Failed { message, .. } => message.clone(),
            updater::Status::Unsupported => "This development build checks releases manually.".to_string(),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(space::S4))
            .child(settings_card(
                "Hephzibah Bible",
                format!("Version {} · Native GPUI Desktop Edition", updater::CURRENT),
                palette,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S3))
                    .child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::UI.size))
                            .text_color(palette.ink_2)
                            .child(
                                "Fast, local-first desktop Bible study & live church presentation built in Rust with GPU-accelerated GPUI rendering.",
                            ),
                    )
                    .child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::SMALL.size))
                            .text_color(palette.ink_3)
                            .child("Source code licensed under MIT. Bundled Bible translations are Public Domain."),
                    )
                    .child(Divider::horizontal(palette))
                    .child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::UI_STRONG.size))
                            .text_color(palette.ink)
                            .child(status_label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(space::S2))
                            .child(
                                Button::new("about-check-upd", "Check for Updates…", theme)
                                    .kind(ButtonKind::Primary)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_chk(SettingsEvent::CheckForUpdates, cx)),
                            )
                            .when(matches!(status, updater::Status::Available { .. }), |this| {
                                this.child(
                                    Button::new("about-install-upd", "Install Update", theme)
                                        .kind(ButtonKind::Primary)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| cb_inst(SettingsEvent::InstallUpdate, cx)),
                                )
                            })
                            .when(matches!(status, updater::Status::Failed { .. }), |this| {
                                this.child(
                                    Button::new("about-retry-upd", "Retry", theme)
                                        .kind(ButtonKind::Secondary)
                                        .size(ButtonSize::Compact)
                                        .on_click(move |_, _, cx| cb_retry(SettingsEvent::RetryUpdate, cx)),
                                )
                            })
                            .child(
                                Button::new("about-rel-notes", "Release Notes ↗", theme)
                                    .kind(ButtonKind::Ghost)
                                    .size(ButtonSize::Compact)
                                    .on_click(move |_, _, cx| cb_rel(SettingsEvent::OpenReleaseNotes, cx)),
                            ),
                    ),
            ))
    }
}

fn settings_card(
    title: &'static str,
    subtitle: impl Into<SharedString>,
    palette: &'static Palette,
    content: impl IntoElement,
) -> impl IntoElement {
    let sub: SharedString = subtitle.into();
    div()
        .w_full()
        .p(px(space::S4))
        .rounded(px(radius::LG))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .flex()
        .flex_col()
        .gap(px(space::S3))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::UI_TITLE.size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.ink)
                        .child(title),
                )
                .when(!sub.is_empty(), |this| {
                    this.child(
                        div()
                            .font_family(theme::UI_FONT)
                            .text_size(px(text::SMALL.size))
                            .text_color(palette.ink_2)
                            .child(sub),
                    )
                }),
        )
        .child(content)
}

fn setting_row(
    label: &'static str,
    description: impl Into<SharedString>,
    control: impl IntoElement,
    palette: &'static Palette,
) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(space::S3))
        .child(
            div()
                .flex_1()
                .min_w(px(180.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::UI_STRONG.size))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.ink)
                        .child(label),
                )
                .child(
                    div()
                        .font_family(theme::UI_FONT)
                        .text_size(px(text::SMALL.size))
                        .text_color(palette.ink_2)
                        .child(description.into()),
                ),
        )
        .child(control)
}

#[allow(clippy::too_many_arguments)]
fn toggle_row(
    label: &'static str,
    description: &'static str,
    on: bool,
    id: &'static str,
    theme: Theme,
    palette: &'static Palette,
    on_toggle: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    setting_row(
        label,
        description,
        Button::new(id, if on { "On" } else { "Off" }, theme)
            .kind(if on { ButtonKind::Primary } else { ButtonKind::Secondary })
            .size(ButtonSize::Compact)
            .on_click(move |_, _, cx| on_toggle(cx)),
        palette,
    )
}

/// Converts a GPUI `Keystroke` into our `keymap::Chord` persisted spec format (`ctrl+alt+shift+cmd+K`).
pub fn keystroke_to_spec(ks: &gpui::Keystroke) -> Option<String> {
    let raw = ks.key.as_str();
    let key_name = match raw {
        "escape" | "tab" | "enter" | "backspace" | "delete" => return None,
        k if k.len() == 1 => k.to_uppercase(),
        "left" => "ArrowLeft".into(),
        "right" => "ArrowRight".into(),
        "up" => "ArrowUp".into(),
        "down" => "ArrowDown".into(),
        k if k.starts_with('f') && k[1..].chars().all(|c| c.is_ascii_digit()) => k.to_uppercase(),
        other => other.to_string(),
    };
    let mut parts: Vec<String> = Vec::new();
    if ks.modifiers.control {
        parts.push("ctrl".into());
    }
    if ks.modifiers.alt {
        parts.push("alt".into());
    }
    if ks.modifiers.shift {
        parts.push("shift".into());
    }
    if ks.modifiers.platform {
        parts.push("cmd".into());
    }
    parts.push(key_name);
    let spec = parts.join("+");
    keymap::Chord::parse(&spec).map(|c| c.spec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keystroke_converts_to_valid_chord_spec() {
        let ks = gpui::Keystroke::parse("cmd-shift-k").unwrap();
        let spec = keystroke_to_spec(&ks).expect("valid chord");
        assert_eq!(spec, "shift+cmd+K");
        assert!(keymap::Chord::parse(&spec).is_some());

        let esc = gpui::Keystroke::parse("escape").unwrap();
        assert!(keystroke_to_spec(&esc).is_none());
    }
}
