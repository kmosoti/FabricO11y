//! Validate the optional desk palette and generate its two renderer inputs.

use serde::Deserialize;
use std::{collections::BTreeMap, fmt::Write as _, fs, path::Path};

const DESK: &str = "frontend/evidence-desk";
const SOURCE: &str = "tokens/palette.json";
const CSS: &str = "src/palette.generated.css";
const RENDERER: &str = "tokens/renderer-palette.generated.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Palette {
    version: u32,
    colors: Vec<Color>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Color {
    name: String,
    #[serde(rename = "$value")]
    value: String,
}

const TEXT: &[(&str, &str)] = &[
    ("desk-text", "desk-canvas"),
    ("desk-text", "desk-input"),
    ("desk-muted", "desk-canvas"),
    ("desk-muted", "desk-selection"),
    ("desk-header-text", "desk-header"),
    ("desk-header-separator", "desk-header"),
    ("desk-chip-text", "desk-selection"),
    ("desk-button-text", "desk-input"),
    ("desk-button-text", "desk-button-hover"),
    ("desk-button-text", "desk-selection"),
    ("desk-action-text", "desk-action"),
    ("desk-action-text", "desk-action-hover"),
];
const NON_TEXT: &[(&str, &str)] = &[
    ("desk-control-border", "desk-input"),
    ("desk-control-border", "desk-canvas"),
    ("desk-control-border", "desk-button-hover"),
    ("desk-focus", "desk-canvas"),
    ("desk-focus", "desk-input"),
    ("desk-focus", "desk-selection"),
    ("desk-selected-mark", "desk-selection"),
    ("desk-action", "desk-canvas"),
];
const RENDERER_COLORS: &[&str] = &[
    "desk-canvas",
    "desk-text",
    "desk-muted",
    "desk-focus",
    "desk-selection",
    "desk-selected-mark",
];

fn tier(name: &str) -> Option<usize> {
    ["color-", "semantic-", "desk-"]
        .iter()
        .position(|prefix| name.starts_with(prefix) && name.len() > prefix.len())
}

fn alias(value: &str) -> Option<&str> {
    value.strip_prefix('{')?.strip_suffix('}')
}

fn luminance(color: &str) -> f64 {
    [1, 3, 5]
        .into_iter()
        .zip([0.2126, 0.7152, 0.0722])
        .map(|(index, weight)| {
            let channel = f64::from(u8::from_str_radix(&color[index..index + 2], 16).unwrap());
            let channel = channel / 255.0;
            let linear = if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            };
            weight * linear
        })
        .sum()
}

fn resolve<'a>(colors: &BTreeMap<&'a str, &'a str>, mut name: &'a str) -> Result<&'a str, String> {
    let mut visited = Vec::new();
    loop {
        if visited.contains(&name) {
            return Err(format!("palette alias cycle at {name}: {visited:?}"));
        }
        visited.push(name);
        let value = colors
            .get(name)
            .ok_or_else(|| format!("missing palette color {name}"))?;
        match alias(value) {
            Some(target) => name = target,
            None => return Ok(value),
        }
    }
}

fn render(source: &str, stylesheet: &str) -> Result<(String, String), String> {
    let palette: Palette = serde_json::from_str(source).map_err(|err| err.to_string())?;
    if palette.version != 1 {
        return Err(format!("unsupported palette version {}", palette.version));
    }
    let mut colors = BTreeMap::new();
    for Color { name, value } in &palette.colors {
        if tier(name).is_none()
            || name.split('-').any(|segment| {
                segment.is_empty()
                    || !segment
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
        {
            return Err(format!("invalid palette name {name:?}"));
        }
        if colors.insert(name.as_str(), value.as_str()).is_some() {
            return Err(format!("duplicate palette color {name}"));
        }
        if alias(value).is_none()
            && !(value.len() == 7
                && value.starts_with('#')
                && value[1..]
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
        {
            return Err(format!("invalid palette value for {name}: {value:?}"));
        }
    }
    let resolved: BTreeMap<_, _> = colors
        .keys()
        .map(|name| resolve(&colors, name).map(|value| (*name, value)))
        .collect::<Result<_, _>>()?;
    for (&name, &value) in &colors {
        let actual = alias(value).and_then(tier);
        let expected = tier(name).and_then(|tier| tier.checked_sub(1));
        if actual != expected || (actual.is_none() && alias(value).is_some()) {
            return Err(format!("invalid palette alias tier for {name}: {value}"));
        }
    }
    let color = |name: &str| {
        resolved
            .get(name)
            .copied()
            .ok_or_else(|| format!("missing palette role {name}"))
    };
    for reference in stylesheet.split("var(--desk-").skip(1) {
        let (role, _) = reference
            .split_once(')')
            .ok_or("unterminated desk palette reference in style.css")?;
        color(&format!("desk-{role}"))?;
    }
    for (pairs, required) in [(TEXT, 4.5), (NON_TEXT, 3.0)] {
        for &(foreground, background) in pairs {
            let fg = luminance(color(foreground)?);
            let bg = luminance(color(background)?);
            let ratio = (fg.max(bg) + 0.05) / (fg.min(bg) + 0.05);
            if ratio < required {
                return Err(format!(
                    "{foreground} on {background}: contrast {ratio:.3} < {required}"
                ));
            }
        }
    }

    let mut css = String::from("/* Generated by cargo xtask desk-tokens generate. */\n:root {\n");
    for (&name, value) in &resolved {
        if name.starts_with("desk-") {
            writeln!(css, "  --{name}: {value};").unwrap();
        }
    }
    css.push_str("}\n");
    let renderer: BTreeMap<_, _> = RENDERER_COLORS
        .iter()
        .map(|&name| color(name).map(|value| (name, value)))
        .collect::<Result<_, _>>()?;
    let renderer = serde_json::to_string_pretty(&renderer).map_err(|err| err.to_string())?;
    Ok((css, format!("{renderer}\n")))
}

pub fn run(root: &Path, generate: bool) -> Result<(), String> {
    let desk = root.join(DESK);
    let source = fs::read_to_string(desk.join(SOURCE)).map_err(|err| format!("{SOURCE}: {err}"))?;
    let stylesheet = fs::read_to_string(desk.join("src/style.css"))
        .map_err(|err| format!("src/style.css: {err}"))?;
    let (css, renderer) = render(&source, &stylesheet)?;
    for (name, content) in [(CSS, css), (RENDERER, renderer)] {
        let path = desk.join(name);
        if generate {
            fs::write(path, content).map_err(|err| format!("{name}: {err}"))?;
        } else if fs::read_to_string(path).as_deref().ok() != Some(content.as_str()) {
            return Err(format!(
                "{name} drift: run cargo xtask desk-tokens generate"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::render;
    use serde_json::Value;

    const SOURCE: &str = include_str!("../../frontend/evidence-desk/tokens/palette.json");
    const STYLESHEET: &str = include_str!("../../frontend/evidence-desk/src/style.css");

    fn change(name: &str, value: &str) -> String {
        let mut data: Value = serde_json::from_str(SOURCE).unwrap();
        let color = data["colors"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|color| color["name"] == name)
            .unwrap();
        color["$value"] = Value::from(value);
        data.to_string()
    }

    #[test]
    fn renders_identical_artifacts_in_any_source_order() {
        let expected = render(SOURCE, STYLESHEET).unwrap();
        let mut data: Value = serde_json::from_str(SOURCE).unwrap();
        data["colors"].as_array_mut().unwrap().reverse();
        assert_eq!(render(&data.to_string(), STYLESHEET).unwrap(), expected);
        assert!(expected.0.contains("--desk-canvas: #f3f5f1;"));
        assert!(expected.1.contains("\"desk-canvas\": \"#f3f5f1\""));
    }

    #[test]
    fn refuses_missing_cyclic_and_wrong_tier_aliases() {
        for (name, value, failure) in [
            ("desk-text", "{semantic-absent}", "missing palette color"),
            ("color-ink", "{desk-text}", "palette alias cycle"),
            ("desk-text", "{color-ink}", "invalid palette alias tier"),
        ] {
            let err = render(&change(name, value), STYLESHEET).unwrap_err();
            assert!(err.contains(failure), "{err}");
        }
    }

    #[test]
    fn refuses_malformed_colors_and_insufficient_contrast() {
        for (name, value, failure) in [
            ("color-ink", "#01234g", "invalid palette value"),
            ("color-ink", "#ffffff", "desk-text on desk-canvas"),
            (
                "color-control-slate",
                "#879e99",
                "desk-control-border on desk-input",
            ),
        ] {
            let err = render(&change(name, value), STYLESHEET).unwrap_err();
            assert!(err.contains(failure), "{err}");
        }
    }

    #[test]
    fn refuses_a_stylesheet_reference_without_a_palette_role() {
        assert_eq!(
            render(SOURCE, ".row { color: var(--desk-absent); }").unwrap_err(),
            "missing palette role desk-absent"
        );
    }
}
