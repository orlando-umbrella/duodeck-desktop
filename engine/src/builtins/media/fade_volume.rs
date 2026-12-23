//! Fades the system volume to a level over a few seconds: out for a call, down to duck under a voice.
use crate::builtins::{Builtin, KEY, MAC_WINDOWS};
use crate::knobs::AudioSink;
use anyhow::Result;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

pub const ACTION: Builtin = Builtin {
    id: "fade-volume",
    name: "Fade volume",
    os: MAC_WINDOWS,
    controllers: KEY,
    sensitive: false,
    accessibility: false,
    declared: Some(form),
    run: Some(press),
};

fn form() -> Value {
    json!({"Settings":[
        {"key":"percent","type":"number","label":"Fade to (%)","min":0,"max":100,"step":5,"default":0},
        {"key":"seconds","type":"number","label":"Over (seconds)","min":1,"max":60,"step":1,"default":5}
    ],"Icon":"speaker-low"})
}

fn press(settings: &Value) -> Pin<Box<dyn Future<Output = Result<()>> + Send + '_>> {
    Box::pin(run(settings))
}

const TICK: Duration = Duration::from_millis(100);

async fn run(settings: &Value) -> Result<()> {
    let percent = super::exec::int(settings, "percent", 0, 0, 100)?;
    let seconds = super::exec::int(settings, "seconds", 5, 1, 60)?;
    fade(
        crate::knobs::core_audio(),
        percent as f64 / 100.0,
        seconds as u64,
        TICK,
    )
    .await
}

/// Moves the level from where it is to `target` in `seconds`, one step per `tick`. A device with no volume control
/// (HDMI, some DACs) says so rather than doing nothing.
async fn fade(sink: Arc<dyn AudioSink>, target: f64, seconds: u64, tick: Duration) -> Result<()> {
    let from = sink
        .volume()?
        .level
        .ok_or_else(|| anyhow::anyhow!("this output has no volume control"))?;
    let steps = (seconds * 1000 / tick.as_millis().max(1) as u64).max(1);
    for step in 1..=steps {
        sink.set_volume(from + (target - from) * step as f64 / steps as f64)?;
        if step < steps {
            tokio::time::sleep(tick).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knobs::VolumeState;
    use std::sync::Mutex;

    struct Fake(Mutex<Vec<f64>>, Option<f64>);
    impl AudioSink for Fake {
        fn volume(&self) -> Result<VolumeState> {
            Ok(VolumeState {
                level: self.1,
                muted: false,
            })
        }
        fn step_volume(&self, _: f64) -> Result<()> {
            Ok(())
        }
        fn set_volume(&self, level: f64) -> Result<()> {
            self.0.lock().unwrap().push(level);
            Ok(())
        }
        fn toggle_mute(&self) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn the_level_walks_to_the_target_and_ends_on_it() {
        let fake = Arc::new(Fake(Mutex::new(vec![]), Some(0.8)));
        fade(fake.clone(), 0.2, 1, Duration::from_millis(250))
            .await
            .unwrap();
        let levels = fake.0.lock().unwrap().clone();
        assert_eq!(levels.len(), 4);
        assert!(levels.windows(2).all(|w| w[1] < w[0]));
        assert!((levels[3] - 0.2).abs() < 1e-9);
    }

    #[tokio::test]
    async fn an_output_without_a_volume_control_is_refused() {
        let fake = Arc::new(Fake(Mutex::new(vec![]), None));
        assert!(fade(fake, 0.0, 1, TICK).await.is_err());
    }

    #[tokio::test]
    async fn settings_outside_their_range_are_refused() {
        for bad in [
            json!({"percent":101}),
            json!({"seconds":0}),
            json!({"seconds":"5"}),
        ] {
            assert!(run(&bad).await.is_err());
        }
    }
}
