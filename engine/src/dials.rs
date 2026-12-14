//! Encoder translation, implemented against Elgato's public WebSocket API.
use crate::{host::Host, model::Plugin};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

// Key positions occupy 0..256; encoders use a separate internal namespace.
pub const ENCODER_OFFSET: usize = 256;

#[derive(Clone)]
pub struct Feedback {
    pub layout: Value,
    pub values: Value,
    pub triggers: Value,
    /// How far through its range a first-party dial is, 0..1; the phone draws it as an arc around the dial.
    pub level: Option<f64>,
}
impl Default for Feedback {
    fn default() -> Self {
        Self {
            layout: json!("$A0"),
            values: json!({}),
            triggers: json!({}),
            level: None,
        }
    }
}
impl Feedback {
    pub fn from_manifest(plugin: &Plugin, encoder: &Value) -> Result<Self> {
        let mut result = Self::default();
        if let Some(layout) = encoder.get("layout") {
            result.layout = resolve_layout(plugin, layout)?;
        }
        if let Some(triggers) = encoder["TriggerDescription"].as_object() {
            for (key, value) in triggers {
                let mut chars = key.chars();
                if let Some(first) = chars.next() {
                    result.triggers[format!("{}{}", first.to_lowercase(), chars.as_str())] =
                        value.clone();
                }
            }
        }
        Ok(result)
    }
    pub fn render(&self, slot_id: &str) -> Value {
        let mut data = json!({"slotId":slot_id,"layout":self.layout,"values":self.values,"triggerDescription":self.triggers});
        if let Some(level) = self.level {
            data["level"] = json!(level);
        }
        json!({"type":"dial.render","data":data})
    }
}
fn resolve_layout(plugin: &Plugin, layout: &Value) -> Result<Value> {
    let mut layout = match layout.as_str() {
        Some(name) if ["$X1", "$A0", "$A1", "$B1", "$B2", "$C1"].contains(&name) => {
            return Ok(layout.clone());
        }
        Some(name) => serde_json::from_slice(&std::fs::read(plugin.file(name)?)?)?,
        None => layout.clone(),
    };
    if !layout["items"].is_array() || !layout["id"].is_string() {
        bail!("custom layout requires id and items");
    }
    // The phone cannot resolve paths in the computer's plugin bundle.
    for item in layout["items"].as_array_mut().unwrap() {
        if item["type"] == "pixmap"
            && let Some(path) = item["value"].as_str()
        {
            item["value"] = plugin.image(path).map(Value::String).unwrap_or(Value::Null);
        }
    }
    Ok(layout)
}
impl Host {
    pub fn dial_event(&self, device: &str, session: &str, kind: &str, data: &Value) -> Result<()> {
        let deck = self
            .decks
            .get(device)
            .filter(|d| d.session == session && d.relay)
            .context("slots.show required")?;
        let id = data["slotId"].as_str().context("slotId required")?;
        let (position, slot) = deck
            .slots
            .iter()
            .find(|(_, s)| s.context == id && s.controller == "Encoder")
            .context("unknown encoder slotId")?;
        if slot.plugin == crate::computer::PLUGIN_ID {
            let kind_of = crate::knobs::Kind::of(&slot.action).context("unknown dial action")?;
            return self.knob_event(kind_of, kind, data);
        }
        let event = match kind {
            "dial.rotate" => "dialRotate",
            "dial.down" => "dialDown",
            "dial.up" => "dialUp",
            "strip.touch" => "touchTap",
            _ => bail!("unknown dial event"),
        };
        let mut message = self.action_event(event, device, *position, deck, slot);
        let payload = &mut message["payload"];
        if kind == "dial.rotate" {
            let ticks = data["ticks"]
                .as_i64()
                .filter(|v| i32::try_from(*v).is_ok())
                .context("ticks must be a signed 32-bit integer")?;
            let pressed = data["pressed"]
                .as_bool()
                .context("pressed must be boolean")?;
            payload["ticks"] = json!(ticks);
            payload["pressed"] = json!(pressed);
        } else if kind == "strip.touch" {
            if !deck.geometry.strip {
                bail!("touch strip not registered");
            }
            let x = data["x"]
                .as_u64()
                .filter(|v| *v < 200)
                .context("x must be 0..199")?;
            let y = data["y"]
                .as_u64()
                .filter(|v| *v < 100)
                .context("y must be 0..99")?;
            payload["tapPos"] = json!([x, y]);
            payload["hold"] = json!(data["long"].as_bool().context("long must be boolean")?);
        }
        if let Some(tx) = self.connections.get(&slot.plugin) {
            let _ = tx.send(message);
        }
        Ok(())
    }
    pub fn dial_feedback(
        &mut self,
        plugin_id: &str,
        device: &str,
        position: usize,
        msg: &Value,
    ) -> Result<()> {
        let plugin = self
            .plugins
            .iter()
            .find(|p| p.manifest.uuid == plugin_id)
            .context("unknown plugin")?;
        let deck = self.decks.get_mut(device).unwrap();
        let slot = deck.slots.get_mut(&position).unwrap();
        if slot.controller != "Encoder" {
            bail!("feedback requires Encoder");
        }
        match msg["event"].as_str().unwrap_or("") {
            "setFeedbackLayout" => {
                slot.feedback.layout = resolve_layout(plugin, &msg["payload"]["layout"])?;
                slot.feedback.values = json!({});
            }
            "setFeedback" => {
                let values = msg["payload"]
                    .as_object()
                    .context("feedback must be an object")?;
                if values
                    .values()
                    .any(|v| !(v.is_object() || v.is_string() || v.is_number()))
                {
                    bail!("feedback values must be strings, numbers or property objects");
                }
                for (key, value) in values {
                    let mut value = value.clone();
                    if let Some(path) = value.as_str()
                        && let Some(image) = plugin.image(path)
                    {
                        value = json!(image);
                    }
                    if let Some(path) = value["value"].as_str()
                        && let Some(image) = plugin.image(path)
                    {
                        value["value"] = json!(image);
                    }
                    // Scalars update an element's value without discarding its style.
                    let previous = &mut slot.feedback.values[key];
                    if let Some(old) = previous.as_object_mut() {
                        if let Some(new) = value.as_object() {
                            old.extend(new.clone());
                        } else {
                            old.insert("value".into(), value);
                        }
                    } else if let Some(new) = value.as_object() {
                        let mut properties = new.clone();
                        if !previous.is_null() {
                            properties
                                .entry("value")
                                .or_insert_with(|| previous.clone());
                        }
                        *previous = Value::Object(properties);
                    } else {
                        *previous = value;
                    }
                }
            }
            "setTriggerDescription" => {
                let values = msg["payload"]
                    .as_object()
                    .context("trigger descriptions must be an object")?;
                if values.values().any(|v| !v.is_string()) {
                    bail!("trigger descriptions must be strings");
                }
                slot.feedback.triggers = msg["payload"].clone();
            }
            _ => bail!("unknown feedback command"),
        }
        let _ = deck.tx.send(slot.feedback.render(&slot.context));
        Ok(())
    }
}
