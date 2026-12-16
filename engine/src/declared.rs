//! DuoDeck's manifest extension: an action declares its settings, icon and live face as data, so the
//! phone draws a native form and face for it without a phone release (docs/PROTOCOL.md, "Declared
//! settings and faces"). Only the computer runs plugin code; the phone renders this data.
//!
//! ```json
//! "DuoDeck": {
//!   "Settings": [ { "key": "mode", "type": "enum", "label": "Mode", "default": "a",
//!                   "options": [ { "value": "a", "label": "A" } ] } ],
//!   "Icon": "lightning",
//!   "Live": "level"
//! }
//! ```
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;

/// `"DuoDeck"` on a manifest action. Unknown setting types and live kinds fail to parse, so a bundle
/// that uses one is rejected (at discovery and at install) rather than shown with a broken form.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct Declared {
    #[serde(default)]
    pub settings: Vec<Setting>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub live: Option<Live>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SettingType {
    Enum,
    Number,
    Text,
    Toggle,
    App,
    Entity,
}

/// How the phone draws the key's live face. `level`, `onoff` and `text` come from the plugin's
/// `setFeedback` on the key; `image` is the plugin's own `setImage` (drawn full bleed). The same feedback
/// may carry the optional face fields of [`face_extras`]. A new kind would make older engines reject the
/// bundle, so richer faces are fields, never kinds.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Live {
    Level,
    Onoff,
    Text,
    Image,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct SettingOption {
    pub value: Value,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Setting {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: SettingType,
    pub label: String,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub options: Vec<SettingOption>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub step: Option<f64>,
    /// `enum` only: the value is an array of option values (for example hotkey modifiers).
    #[serde(default)]
    pub multiple: bool,
    /// `entity` only: which integration's devices to pick from (for example `home-assistant`).
    #[serde(default)]
    pub integration: Option<String>,
    /// The phone will not save the key until this setting has a value.
    #[serde(default)]
    pub required: bool,
}

const MAX_SETTINGS: usize = 32;
const MAX_OPTIONS: usize = 200;
const MAX_TEXT: usize = 80;
const MAX_DETAIL: usize = 32;
const MAX_NUMBER: usize = 8;
const MAX_UNIT: usize = 6;

fn is_name(s: &str, max: usize, extra: &[char]) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
}

fn is_glyph(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

impl Setting {
    fn validate(&self) -> Result<()> {
        if !is_name(&self.key, 64, &['_', '-', '.']) {
            bail!(
                "setting key {:?} must be 1-64 letters, digits, _ - .",
                self.key
            );
        }
        let label = self.label.trim();
        if label.is_empty() || label.chars().count() > MAX_TEXT {
            bail!("{}: label must be 1-{MAX_TEXT} characters", self.key);
        }
        if self.kind != SettingType::Enum && (!self.options.is_empty() || self.multiple) {
            bail!("{}: options and multiple only apply to enum", self.key);
        }
        if self.kind != SettingType::Number
            && (self.min.is_some() || self.max.is_some() || self.step.is_some())
        {
            bail!("{}: min, max and step only apply to number", self.key);
        }
        if self.kind != SettingType::Entity && self.integration.is_some() {
            bail!("{}: integration only applies to entity", self.key);
        }
        // The phone's app and device pickers store their choice under these keys.
        if self.kind == SettingType::App && self.key != "bundleId" {
            bail!("{}: an app setting's key is bundleId", self.key);
        }
        if self.kind == SettingType::Entity && self.key != "entityId" {
            bail!("{}: an entity setting's key is entityId", self.key);
        }
        let default = self.default.as_ref().filter(|v| !v.is_null());
        match self.kind {
            SettingType::Enum => {
                if self.options.is_empty() || self.options.len() > MAX_OPTIONS {
                    bail!("{}: enum needs 1-{MAX_OPTIONS} options", self.key);
                }
                let mut seen = HashSet::new();
                for option in &self.options {
                    if !(option.value.is_string() || option.value.is_number()) {
                        bail!("{}: option values must be strings or numbers", self.key);
                    }
                    if !seen.insert(option.value.to_string()) {
                        bail!("{}: option {} is listed twice", self.key, option.value);
                    }
                    let label = option.label.trim();
                    if label.is_empty() || label.chars().count() > MAX_TEXT {
                        bail!(
                            "{}: option labels must be 1-{MAX_TEXT} characters",
                            self.key
                        );
                    }
                }
                let known = |v: &Value| seen.contains(&v.to_string());
                match default {
                    None => {}
                    Some(Value::Array(values)) if self.multiple => {
                        if !values.iter().all(known) {
                            bail!("{}: default must only hold option values", self.key);
                        }
                    }
                    Some(value) if !self.multiple && known(value) => {}
                    Some(_) => bail!("{}: default must be one of the options", self.key),
                }
            }
            SettingType::Number => {
                if let (Some(min), Some(max)) = (self.min, self.max)
                    && min > max
                {
                    bail!("{}: min is above max", self.key);
                }
                if self.step.is_some_and(|s| s.is_nan() || s <= 0.0) {
                    bail!("{}: step must be above 0", self.key);
                }
                if let Some(value) = default {
                    let n = value
                        .as_f64()
                        .with_context(|| format!("{}: default must be a number", self.key))?;
                    if self.min.is_some_and(|m| n < m) || self.max.is_some_and(|m| n > m) {
                        bail!("{}: default is outside min..max", self.key);
                    }
                }
            }
            SettingType::Text | SettingType::App => {
                if default.is_some_and(|v| !v.is_string()) {
                    bail!("{}: default must be text", self.key);
                }
            }
            SettingType::Toggle => {
                if default.is_some_and(|v| !v.is_boolean()) {
                    bail!("{}: default must be true or false", self.key);
                }
            }
            SettingType::Entity => {
                if !self
                    .integration
                    .as_deref()
                    .is_some_and(|i| is_name(i, 40, &['-', '_']))
                {
                    bail!(
                        "{}: entity needs an integration such as home-assistant",
                        self.key
                    );
                }
                if default.is_some() {
                    bail!("{}: an entity has no default", self.key);
                }
            }
        }
        Ok(())
    }

    fn to_json(&self) -> Value {
        let mut out = json!({
            "key": self.key,
            "type": match self.kind {
                SettingType::Enum => "enum",
                SettingType::Number => "number",
                SettingType::Text => "text",
                SettingType::Toggle => "toggle",
                SettingType::App => "app",
                SettingType::Entity => "entity",
            },
            "label": self.label.trim(),
        });
        if let Some(default) = self.default.as_ref().filter(|v| !v.is_null()) {
            out["default"] = default.clone();
        }
        if !self.options.is_empty() {
            out["options"] = self
                .options
                .iter()
                .map(|o| json!({"value": o.value, "label": o.label.trim()}))
                .collect();
        }
        for (name, value) in [("min", self.min), ("max", self.max), ("step", self.step)] {
            if let Some(value) = value {
                out[name] = json!(value);
            }
        }
        if self.multiple {
            out["multiple"] = json!(true);
        }
        if let Some(integration) = &self.integration {
            out["integration"] = json!(integration);
        }
        if self.required {
            out["required"] = json!(true);
        }
        out
    }
}

impl Declared {
    pub fn validate(&self) -> Result<()> {
        if self.settings.len() > MAX_SETTINGS {
            bail!("at most {MAX_SETTINGS} settings");
        }
        let mut keys = HashSet::new();
        for setting in &self.settings {
            setting.validate()?;
            if !keys.insert(setting.key.as_str()) {
                bail!("setting {} is declared twice", setting.key);
            }
        }
        if let Some(icon) = &self.icon
            && !is_glyph(icon)
        {
            bail!("Icon {icon:?} must be a glyph name such as lightning");
        }
        Ok(())
    }

    /// The `duodeck` object of an action descriptor in `engine.info` and `plugin.list`.
    pub fn to_json(&self) -> Value {
        let mut out = json!({
            "settings": self.settings.iter().map(Setting::to_json).collect::<Vec<_>>(),
        });
        if let Some(icon) = &self.icon {
            out["icon"] = json!(icon);
        }
        if let Some(live) = self.live {
            out["live"] = json!(live.as_str());
        }
        out
    }

    /// Parses and validates a declaration written as manifest JSON (used for the built-ins too).
    pub fn from_manifest_json(value: Value) -> Result<Self> {
        let declared: Self = serde_json::from_value(value)?;
        declared.validate()?;
        Ok(declared)
    }
}

impl Live {
    pub fn as_str(self) -> &'static str {
        match self {
            Live::Level => "level",
            Live::Onoff => "onoff",
            Live::Text => "text",
            Live::Image => "image",
        }
    }

    /// Turns a key's `setFeedback` payload into its `slot.render` `value`: the kind's own reading plus
    /// the face fields. An `image` face draws `setImage`, so its feedback is only a `glyph` over it.
    pub fn feedback_value(self, payload: &Value) -> Result<Value> {
        let mut value = match self {
            Live::Level => {
                let value = payload["value"]
                    .as_f64()
                    .filter(|v| (0.0..=100.0).contains(v))
                    .context("level feedback needs value 0-100")?;
                json!({"kind": "declared", "live": "level", "value": value})
            }
            Live::Onoff => {
                let on = payload["on"]
                    .as_bool()
                    .context("onoff feedback needs on: true or false")?;
                json!({"kind": "declared", "live": "onoff", "on": on})
            }
            Live::Text => {
                let text = payload["text"]
                    .as_str()
                    .filter(|t| t.chars().count() <= 64)
                    .context("text feedback needs text of at most 64 characters")?;
                json!({"kind": "declared", "live": "text", "text": text})
            }
            Live::Image => {
                let glyph = payload["glyph"].as_str().context(
                    "image faces use setImage; their feedback is only a glyph over the image",
                )?;
                let mut value = json!({"kind": "declared", "live": "image"});
                if !glyph.is_empty() {
                    if !is_glyph(glyph) {
                        bail!("glyph must be a glyph name such as lightning");
                    }
                    value["glyph"] = json!(glyph);
                }
                return Ok(value);
            }
        };
        face_extras(payload, value.as_object_mut().unwrap())?;
        Ok(value)
    }
}

/// The optional fields of a declared face, one flat shape for every kind (docs/PROTOCOL.md, "Richer
/// faces"). `null` and empty text mean "not set"; any other field is ignored; a field that breaks its
/// limit refuses the whole feedback, so a plugin author sees the mistake.
fn face_extras(payload: &Value, out: &mut serde_json::Map<String, Value>) -> Result<()> {
    let text = |name: &str, max: usize| -> Result<Option<&str>> {
        match &payload[name] {
            Value::Null => Ok(None),
            Value::String(s) if s.chars().count() <= max => {
                Ok(Some(s.as_str()).filter(|s| !s.is_empty()))
            }
            _ => bail!("{name} must be text of at most {max} characters"),
        }
    };
    for (name, max) in [
        ("detail", MAX_DETAIL),
        ("number", MAX_NUMBER),
        ("unit", MAX_UNIT),
    ] {
        if let Some(value) = text(name, max)? {
            out.insert(name.into(), json!(value));
        }
    }
    if out.contains_key("unit") && !out.contains_key("number") {
        bail!("unit needs a number");
    }
    if !payload["bar"].is_null() && !payload["ring"].is_null() {
        bail!("a face has a bar or a ring, not both");
    }
    for name in ["bar", "ring"] {
        if !payload[name].is_null() {
            let value = payload[name]
                .as_f64()
                .filter(|v| (0.0..=100.0).contains(v))
                .with_context(|| format!("{name} must be 0-100"))?;
            out.insert(name.into(), json!(value));
        }
    }
    if let Some(glyph) = text("glyph", 40)? {
        if !is_glyph(glyph) {
            bail!("glyph must be a glyph name such as lightning");
        }
        out.insert("glyph".into(), json!(glyph));
    }
    if let Some(cap) = text("cap", 8)? {
        if !matches!(cap, "cream" | "charcoal" | "accent") {
            bail!("cap must be cream, charcoal or accent");
        }
        out.insert("cap".into(), json!(cap));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: Value) -> Result<Declared> {
        Declared::from_manifest_json(value)
    }

    #[test]
    fn parses_every_type_and_serialises_for_the_phone() {
        let declared = parse(json!({
            "Settings": [
                {"key": "mode", "type": "enum", "label": "Mode", "default": "up",
                 "options": [{"value": "up", "label": "Up"}, {"value": "down", "label": "Down"}]},
                {"key": "level", "type": "number", "label": "Level", "min": 0, "max": 100, "step": 5, "default": 50},
                {"key": "name", "type": "text", "label": "Name", "required": true},
                {"key": "loud", "type": "toggle", "label": "Loud", "default": false},
                {"key": "bundleId", "type": "app", "label": "App"},
                {"key": "entityId", "type": "entity", "label": "Light", "integration": "home-assistant"},
                {"key": "mods", "type": "enum", "label": "Modifiers", "multiple": true, "default": ["a"],
                 "options": [{"value": "a", "label": "A"}, {"value": "b", "label": "B"}]}
            ],
            "Icon": "speaker-high",
            "Live": "level"
        }))
        .unwrap();
        let out = declared.to_json();
        assert_eq!(out["icon"], "speaker-high");
        assert_eq!(out["live"], "level");
        assert_eq!(out["settings"].as_array().unwrap().len(), 7);
        assert_eq!(
            out["settings"][0],
            json!({"key":"mode","type":"enum","label":"Mode","default":"up","options":[{"value":"up","label":"Up"},{"value":"down","label":"Down"}]})
        );
        assert_eq!(out["settings"][1]["step"], 5.0);
        assert_eq!(out["settings"][5]["integration"], "home-assistant");
        assert_eq!(out["settings"][6]["multiple"], true);
        assert!(out["settings"][2].get("default").is_none());
        assert_eq!(out["settings"][2]["required"], true);
        assert!(out["settings"][0].get("required").is_none());
    }

    #[test]
    fn rejects_unknown_types_and_live_kinds() {
        assert!(
            parse(json!({"Settings": [{"key": "c", "type": "colour", "label": "C"}]})).is_err()
        );
        assert!(parse(json!({"Live": "video"})).is_err());
    }

    #[test]
    fn rejects_inconsistent_settings() {
        let bad = [
            json!({"key": "", "type": "text", "label": "X"}),
            json!({"key": "a b", "type": "text", "label": "X"}),
            json!({"key": "a", "type": "text", "label": " "}),
            json!({"key": "a", "type": "enum", "label": "X"}),
            json!({"key": "a", "type": "enum", "label": "X", "default": "z", "options": [{"value": "y", "label": "Y"}]}),
            json!({"key": "a", "type": "enum", "label": "X", "options": [{"value": "y", "label": "Y"}, {"value": "y", "label": "Y2"}]}),
            json!({"key": "a", "type": "enum", "label": "X", "options": [{"value": true, "label": "Y"}]}),
            json!({"key": "a", "type": "number", "label": "X", "min": 5, "max": 1}),
            json!({"key": "a", "type": "number", "label": "X", "step": 0}),
            json!({"key": "a", "type": "number", "label": "X", "max": 10, "default": 11}),
            json!({"key": "a", "type": "number", "label": "X", "default": "1"}),
            json!({"key": "a", "type": "toggle", "label": "X", "default": "yes"}),
            json!({"key": "a", "type": "text", "label": "X", "options": [{"value": "y", "label": "Y"}]}),
            json!({"key": "a", "type": "text", "label": "X", "min": 1}),
            json!({"key": "a", "type": "entity", "label": "X"}),
            json!({"key": "a", "type": "text", "label": "X", "integration": "home-assistant"}),
            json!({"key": "app", "type": "app", "label": "X"}),
            json!({"key": "light", "type": "entity", "label": "X", "integration": "home-assistant"}),
        ];
        for setting in bad {
            assert!(
                parse(json!({"Settings": [setting.clone()]})).is_err(),
                "{setting}"
            );
        }
        let twice = json!({"key": "a", "type": "text", "label": "X"});
        assert!(parse(json!({"Settings": [twice.clone(), twice]})).is_err());
        assert!(parse(json!({"Icon": "Not A Glyph"})).is_err());
    }

    #[test]
    fn feedback_values_per_live_kind() {
        assert_eq!(
            Live::Level.feedback_value(&json!({"value": 42})).unwrap(),
            json!({"kind":"declared","live":"level","value":42.0})
        );
        assert!(Live::Level.feedback_value(&json!({"value": 142})).is_err());
        assert_eq!(
            Live::Onoff.feedback_value(&json!({"on": true})).unwrap()["on"],
            true
        );
        assert!(Live::Onoff.feedback_value(&json!({"on": "yes"})).is_err());
        assert_eq!(
            Live::Text.feedback_value(&json!({"text": "21°"})).unwrap()["text"],
            "21°"
        );
        assert!(
            Live::Text
                .feedback_value(&json!({"text": "x".repeat(65)}))
                .is_err()
        );
        assert!(Live::Image.feedback_value(&json!({})).is_err());
    }

    #[test]
    fn face_fields_ride_the_reading_within_their_limits() {
        assert_eq!(
            Live::Level
                .feedback_value(&json!({
                    "value": 62, "ring": 62, "number": "62", "unit": "%", "detail": "L 91 · R 89",
                    "glyph": "battery-charging", "cap": "accent", "somethingNew": {"x": 1}
                }))
                .unwrap(),
            json!({"kind":"declared","live":"level","value":62.0,"ring":62.0,"number":"62","unit":"%",
                   "detail":"L 91 · R 89","glyph":"battery-charging","cap":"accent"})
        );
        // Unset fields leave the plain reading older phones know.
        assert_eq!(
            Live::Text
                .feedback_value(&json!({"text": "21°", "detail": "", "bar": null}))
                .unwrap(),
            json!({"kind":"declared","live":"text","text":"21°"})
        );
        for bad in [
            json!({"bar": 10, "ring": 10}),
            json!({"bar": 101}),
            json!({"ring": "half"}),
            json!({"detail": "x".repeat(33)}),
            json!({"number": 12}),
            json!({"number": "123456789"}),
            json!({"number": "1", "unit": "minutes"}),
            json!({"unit": "%"}),
            json!({"glyph": "Not A Glyph"}),
            json!({"cap": "red"}),
            json!({"detail": ["two", "lines"]}),
        ] {
            let mut payload = bad.clone();
            payload["on"] = json!(true);
            assert!(Live::Onoff.feedback_value(&payload).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_image_face_takes_only_a_glyph_over_it() {
        assert_eq!(
            Live::Image
                .feedback_value(&json!({"glyph": "pause", "ring": 5, "cap": "accent"}))
                .unwrap(),
            json!({"kind":"declared","live":"image","glyph":"pause"})
        );
        assert_eq!(
            Live::Image.feedback_value(&json!({"glyph": ""})).unwrap(),
            json!({"kind":"declared","live":"image"})
        );
        assert!(
            Live::Image
                .feedback_value(&json!({"glyph": "A B"}))
                .is_err()
        );
    }
}
