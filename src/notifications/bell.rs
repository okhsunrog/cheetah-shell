//! Sound and vibration of a notification. feedbackd's theme and the profile
//! that the user has chosen decide what comes of an event.
use crate::services::Services;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use zbus::{connection::Builder, zvariant::Value};

/// Messages that arrive together, as after a time without network, make one
/// sound.
const TOGETHER: Duration = Duration::from_secs(2);

#[zbus::proxy(
    interface = "org.sigxcpu.Feedback",
    default_service = "org.sigxcpu.Feedback",
    default_path = "/org/sigxcpu/Feedback",
    gen_blocking = false
)]
trait Feedback {
    fn trigger_feedback(
        &self,
        app_id: &str,
        event: &str,
        hints: HashMap<&str, Value<'_>>,
        timeout: i32,
    ) -> zbus::Result<u32>;
}

/// The event for a category of the notification specification. What has none is
/// most often a message.
pub fn event(category: &str) -> &'static str {
    match category {
        "call.incoming" => "phone-incoming-call",
        _ => match category.split('.').next() {
            Some("email") => "message-new-email",
            Some("device" | "network" | "transfer" | "presence") => "notification-new-generic",
            _ => "message-new-instant",
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ring {
    pub app: String,
    pub event: &'static str,
    /// The application makes its own sound. It may still vibrate.
    pub silent: bool,
}

#[derive(Default)]
pub struct Bell {
    out: Option<UnboundedSender<Ring>>,
    last: Option<Instant>,
}

impl Bell {
    pub fn new(services: &Services) -> Self {
        let (out, mut rings) = unbounded_channel();
        services.spawn(async move {
            let mut feedback = None;
            while let Some(ring) = rings.recv().await {
                if let Err(e) = play(&mut feedback, &ring).await {
                    tracing::warn!(%e, "no feedback for a notification");
                    feedback = None;
                }
            }
        });
        Self {
            out: Some(out),
            last: None,
        }
    }

    pub fn ring(&mut self, ring: Ring, urgent: bool, now: Instant) {
        if urgent || self.due(now) {
            self.last = Some(now);
            if let Some(out) = &self.out {
                let _ = out.send(ring);
            }
        }
    }

    fn due(&self, now: Instant) -> bool {
        self.last.is_none_or(|t| now.duration_since(t) >= TOGETHER)
    }
}

async fn play(feedback: &mut Option<FeedbackProxy<'static>>, ring: &Ring) -> zbus::Result<()> {
    if feedback.is_none() {
        let bus = Builder::session()?
            .method_timeout(Duration::from_secs(3))
            .build()
            .await?;
        *feedback = Some(FeedbackProxy::new(&bus).await?);
    }
    if let Some(proxy) = feedback {
        let hints = ring
            .silent
            .then(|| ("profile", Value::from("quiet")))
            .into_iter()
            .collect();
        proxy
            .trigger_feedback(&ring.app, ring.event, hints, -1)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_follow_the_category() {
        for (category, wanted) in [
            ("", "message-new-instant"),
            ("im.received", "message-new-instant"),
            ("email.arrived", "message-new-email"),
            ("call.incoming", "phone-incoming-call"),
            ("call.unanswered", "message-new-instant"),
            ("transfer.complete", "notification-new-generic"),
        ] {
            assert_eq!(event(category), wanted, "{category}");
        }
    }

    #[test]
    fn messages_that_come_together_ring_once_but_a_critical_one_always() {
        let (out, mut rings) = unbounded_channel();
        let mut bell = Bell {
            out: Some(out),
            last: None,
        };
        let start = Instant::now();
        for (ms, urgent, heard) in [
            (0, false, true),
            (300, false, false),
            (900, true, true),
            (2500, false, false),
            (3000, false, true),
        ] {
            let ring = Ring {
                app: "a".into(),
                event: event(""),
                silent: false,
            };
            bell.ring(ring, urgent, start + Duration::from_millis(ms));
            assert_eq!(rings.try_recv().is_ok(), heard, "{ms}");
        }
    }
}
