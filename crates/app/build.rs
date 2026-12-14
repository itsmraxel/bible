//! Generates `gpui_tokens.rs` from `assets/design-tokens.json` (GPUI `Hsla` palettes,
//! multi-layer `BoxShadow` elevations, `TypeStyle` definitions, and metric constants),
//! compiles the macOS CoreAudio Process Tap helper, and embeds Windows executable resources.

use std::fmt::Write;

use serde_json::Value;

const TOKENS: &str = "assets/design-tokens.json";

/// Colour roles shared by every theme, in `Palette` field order.
const ROLES: [&str; 24] = [
    "paper",
    "sidebar",
    "surface",
    "toolbar",
    "glass",
    "field",
    "raised",
    "fill",
    "fill_strong",
    "separator",
    "border",
    "scrim",
    "ink",
    "ink_2",
    "ink_3",
    "verse",
    "rubric",
    "accent",
    "on_accent",
    "accent_soft",
    "selection",
    "focus",
    "danger",
    "success",
];

/// Highlight colours in key order (1–6), matching `HighlightColor::ALL`.
const HIGHLIGHTS: [&str; 6] = ["yellow", "green", "blue", "pink", "purple", "orange"];

const SHADOWS: [&str; 5] = ["control", "panel", "popover", "modal", "knob"];

fn main() {
    println!("cargo:rerun-if-changed={TOKENS}");
    let src = std::fs::read_to_string(TOKENS).unwrap_or_else(|e| panic!("{TOKENS}: {e}"));
    let json: Value = serde_json::from_str(&src).unwrap_or_else(|e| panic!("{TOKENS}: {e}"));

    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out_dir.join("gpui_tokens.rs"), generate_gpui_tokens(&json)).unwrap();

    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        macos_audio_tap();
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
    }
}

/// Compiles the native macOS 14.2+ CoreAudio Process Tap helper (`src/stt/macos_tap.m`) for
/// direct system audio capture without a third-party virtual audio driver.
#[cfg(target_os = "macos")]
fn macos_audio_tap() {
    println!("cargo:rerun-if-changed=src/stt/macos_tap.m");
    cc::Build::new().file("src/stt/macos_tap.m").flag("-fobjc-arc").compile("bible_macos_tap");
    println!("cargo:rustc-link-lib=framework=CoreAudio");
    println!("cargo:rustc-link-lib=framework=CoreFoundation");
    println!("cargo:rustc-link-lib=framework=Foundation");
}

/// The Windows executable's icon and version information, from `packaging/windows`.
/// (`gpui_platform` already embeds GPUI's `RT_MANIFEST` resource with PerMonitorV2 DPI
/// awareness, `asInvoker`, Windows 10/11 compatibility, and Common Controls v6.)
fn windows_resources() {
    let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest_dir.join("../..");
    let packaging = root.join("packaging/windows");
    let (icon, license) = (packaging.join("bible-rs.ico"), root.join("LICENSE"));
    for f in [&icon, &license] {
        println!("cargo:rerun-if-changed={}", f.display());
    }
    let copyright = std::fs::read_to_string(&license)
        .ok()
        .and_then(|l| l.lines().find(|l| l.starts_with("Copyright")).map(str::to_string))
        .unwrap_or_default();
    let env = |k: &str| std::env::var(k).unwrap();
    let (version, major, minor, patch) = (
        env("CARGO_PKG_VERSION"),
        env("CARGO_PKG_VERSION_MAJOR"),
        env("CARGO_PKG_VERSION_MINOR"),
        env("CARGO_PKG_VERSION_PATCH"),
    );
    let path = |p: &std::path::Path| p.display().to_string().replace('\\', "/");
    let rc = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3f
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "Hephzibah Bible"
      VALUE "FileDescription", "Hephzibah Bible"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "hephzibah-bible"
      VALUE "LegalCopyright", "{copyright}. MIT License."
      VALUE "OriginalFilename", "hephzibah-bible.exe"
      VALUE "ProductName", "Hephzibah Bible"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        icon = path(&icon),
        copyright = copyright.replace('"', "'"),
    );
    let rc_file = std::path::Path::new(&env("OUT_DIR")).join("bible-rs.rc");
    std::fs::write(&rc_file, rc).unwrap();
    match embed_resource::compile(&rc_file, embed_resource::NONE) {
        embed_resource::CompilationResult::Ok => {}
        other if cfg!(windows) => panic!("Windows resources: {other}"),
        other => println!("cargo:warning=Windows resources skipped ({other}); the .exe has no icon"),
    }
}

/// Collects numeric leaves of an object as `NAME_PATH` constants; strings and arrays are skipped.
fn flatten(v: &Value, prefix: &str, group: &str, out: &mut Vec<(String, f32)>) {
    let Some(obj) = v.as_object() else { panic!("{TOKENS}: {group} is not an object") };
    for (k, v) in obj {
        let name = if prefix.is_empty() { const_name(k) } else { format!("{prefix}_{}", const_name(k)) };
        let name = if name.starts_with(|c: char| c.is_ascii_digit()) {
            format!("{}{name}", group[..1].to_uppercase())
        } else {
            name
        };
        match v {
            Value::Number(n) => out.push((name, n.as_f64().unwrap() as f32)),
            Value::Object(_) => flatten(v, &name, group, out),
            _ => {}
        }
    }
}

fn const_name(k: &str) -> String {
    k.replace(['-', '.'], "_").to_uppercase()
}

/// Generates `gpui_tokens.rs` with GPUI `Hsla` palettes, multi-layer `BoxShadow` elevations,
/// `TypeStyle` definitions, and design-system metric constants.
fn generate_gpui_tokens(json: &Value) -> String {
    let mut out = String::from(
        "// @generated by build.rs from assets/design-tokens.json: edit the JSON, not this file.\n\n",
    );

    let color = &json["color"];
    let highlight = |h: &str, theme: Option<&str>| -> String {
        let new = &color["highlight"][h];
        let v = match theme {
            None if new.is_object() => &new["swatch"],
            None => &color["highlight_swatch"][h],
            Some(t) if new.is_object() => &new[t],
            Some(t) => &color[t]["highlight"][h],
        };
        hex_hsla(v, &format!("highlight.{h}.{}", theme.unwrap_or("swatch")))
    };

    let swatches: Vec<String> = HIGHLIGHTS.iter().map(|h| highlight(h, None)).collect();
    writeln!(out, "pub const SWATCHES: [Hsla; 6] = [{}];\n", swatches.join(", ")).unwrap();

    for theme in ["light", "dark", "sepia"] {
        let c = &color[theme];
        writeln!(out, "pub static {}: Palette = Palette {{", theme.to_uppercase()).unwrap();
        for role in ROLES {
            writeln!(out, "    {role}: {},", hex_hsla(&c[role], &format!("{theme}.{role}"))).unwrap();
        }
        let hl: Vec<String> = HIGHLIGHTS.iter().map(|h| highlight(h, Some(theme))).collect();
        writeln!(out, "    highlights: [{}],", hl.join(", ")).unwrap();
        writeln!(out, "    swatches: SWATCHES,").unwrap();
        writeln!(out, "    shadows: Shadows {{").unwrap();
        for s in SHADOWS {
            let layers = json["shadow"][s][theme]["layers"]
                .as_array()
                .unwrap_or_else(|| panic!("shadow.{s}.{theme}.layers"));
            let rendered: Vec<String> = layers
                .iter()
                .enumerate()
                .map(|(idx, l)| {
                    let num = |k: &str| {
                        l[k].as_f64()
                            .unwrap_or_else(|| panic!("shadow.{s}.{theme}.layers[{idx}].{k}"))
                            as f32
                    };
                    let x = num("x");
                    let y = num("y");
                    let blur = num("blur");
                    let spread = num("spread");
                    let col = hex_hsla(&l["color"], &format!("shadow.{s}.{theme}.layers[{idx}].color"));
                    format!(
                        "BoxShadow {{ color: {col}, offset: point(px({x:?}), px({y:?})), blur_radius: px({blur:?}), spread_radius: px({spread:?}), inset: false }}"
                    )
                })
                .collect();
            writeln!(out, "        {s}: [{}],", rendered.join(", ")).unwrap();
        }
        writeln!(out, "    }},\n}};\n").unwrap();
    }

    let traffic = &color["traffic_lights"];
    writeln!(out, "pub mod traffic_lights {{\n    use gpui::{{Hsla, hsla}};").unwrap();
    for k in ["close", "minimize", "zoom"] {
        writeln!(out, "    pub const {}: Hsla = {};", k.to_uppercase(), hex_hsla(&traffic[k], k)).unwrap();
    }
    writeln!(out, "}}\n").unwrap();

    let state = &json["state"];
    writeln!(out, "pub mod state_colors {{\n    use gpui::{{Hsla, hsla}};").unwrap();
    for k in ["hover_wash_light", "pressed_wash_light", "hover_wash_dark", "pressed_wash_dark"] {
        writeln!(out, "    pub const {}: Hsla = {};", k.to_uppercase(), hex_hsla(&state[k], k)).unwrap();
    }
    writeln!(out, "}}\n").unwrap();

    writeln!(out, "pub mod text {{\n    use super::TypeStyle;").unwrap();
    let styles = json["type"]["styles"].as_object().expect("type.styles");
    for (name, s) in styles {
        let num = |k: &str| s[k].as_f64().unwrap_or_else(|| panic!("type.styles.{name}.{k}"));
        writeln!(
            out,
            "    pub const {}: TypeStyle = TypeStyle {{ reading: {}, size: {:?}, line_height: {:?}, weight: {}, tracking: {:?} }};",
            const_name(name),
            s["family"] == "reading",
            num("size") as f32,
            num("line_height") as f32,
            num("weight") as u16,
            num("tracking_em") as f32,
        )
        .unwrap();
    }
    writeln!(out, "}}\n").unwrap();

    for (group, v) in [
        ("space", &json["space"]),
        ("radius", &json["radius"]),
        ("size", &json["size"]),
        ("titlebar", &json["titlebar"]),
        ("menu", &json["menu"]),
        ("icon", &json["icon"]),
        ("motion", &json["motion"]),
        ("reading", &json["type"]["reading"]),
        ("verse_number", &json["type"]["verse_number"]),
        ("state", &json["state"]),
    ] {
        let mut consts = Vec::new();
        flatten(v, "", group, &mut consts);
        writeln!(out, "pub mod {group} {{").unwrap();
        for (name, v) in consts {
            writeln!(out, "    pub const {name}: f32 = {v:?};").unwrap();
        }
        writeln!(out, "}}\n").unwrap();
    }

    out
}

/// Converts `#RRGGBB` or `#RRGGBBAA` to a `const` `hsla(h, s, l, a)` constructor matching
/// `gpui::Hsla::from(gpui::Rgba)` exactly.
fn hex_hsla(v: &Value, what: &str) -> String {
    let s = v.as_str().unwrap_or_else(|| panic!("{TOKENS}: missing colour {what}"));
    let h = s.strip_prefix('#').unwrap_or_else(|| panic!("{what}: {s} is not #hex"));
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or_else(|_| panic!("{what}: {s}"));
    let a_u8 = match h.len() {
        6 => 255,
        8 => byte(6),
        _ => panic!("{what}: {s} is not #RRGGBB(AA)"),
    };
    let r = byte(0) as f32 / 255.0;
    let g = byte(2) as f32 / 255.0;
    let b = byte(4) as f32 / 255.0;
    let a = a_u8 as f32 / 255.0;

    let max = r.max(g.max(b));
    let min = r.min(g.min(b));
    let delta = max - min;
    let l = (max + min) / 2.0;
    let sat = if l == 0.0 || l == 1.0 {
        0.0
    } else if l < 0.5 {
        delta / (2.0 * l)
    } else {
        delta / (2.0 - 2.0 * l)
    };
    let hue = if delta == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / delta).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };
    format!("hsla({hue:?}, {sat:?}, {l:?}, {a:?})")
}
