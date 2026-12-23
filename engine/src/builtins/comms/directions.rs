//! Opens Maps with directions to a place.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub const ACTION: Builtin = Builtin {
    id: "directions",
    name: "Directions",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[{"key":"address","type":"text","label":"Address or place","required":true}],"Icon":"map-pin"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(async move { crate::computer::open_url(&link(settings, cfg!(windows))?).await })
}

fn link(settings: &Value, windows: bool) -> Result<String> {
    let place = super::mail::encode(crate::computer::text(settings, "address")?.trim());
    Ok(if windows {
        format!("https://www.google.com/maps/dir/?api=1&destination={place}")
    } else {
        format!("https://maps.apple.com/?dirflg=d&daddr={place}")
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn the_place_is_one_encoded_value() {
        let s = json!({"address": "1 Main St & 2nd"});
        assert_eq!(
            super::link(&s, false).unwrap(),
            "https://maps.apple.com/?dirflg=d&daddr=1%20Main%20St%20%26%202nd"
        );
        assert!(
            super::link(&s, true)
                .unwrap()
                .contains("destination=1%20Main")
        );
    }
}
