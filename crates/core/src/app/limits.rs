//! The plan's usage limits as time passes: asked for again when a limit starts over, and a turn
//! the limit stopped continued then, as Claude Code's terminal does. The daemon holds that
//! wait as the session's wake, so the turn goes on with no window to start it.

use jiff::{SignedDuration, Timestamp};
use web_time::SystemTime;

use super::{App, Doing, Event, LimitWait, Request};
use crate::external::wire::{ControlRequest, UsageReport};
use crate::ids::PromptId;
use crate::ipc::WakeReason;
use crate::present::Frontend;

/// What Claude Code's terminal sends, unseen, once the limit has reset (Claude Code 2.1.x).
const CONTINUE_PROMPT: &str = "Your claude.ai usage limit has reset. Continue the task you were working on when the limit was reached; do not repeat work that is already complete.";

/// How long after a limit's reset time it is asked about, or the turn goes on: the plan's
/// numbers take a moment to catch up.
const AFTER_RESET: SignedDuration = SignedDuration::from_secs(30);

impl<F: Frontend> App<F> {
    /// Asks Claude Code when the limit resets, after a turn ended on the plan's usage limit.
    pub(super) fn limit_reached(&mut self) {
        self.column.status.limit_wait = LimitWait::Asking;
        if !self.ask_limits() {
            self.limits_reported(None);
        }
    }

    /// Asks Claude Code for the plan's limits, if it runs; `usage_answered` takes the answer.
    fn ask_limits(&mut self) -> bool {
        let backend = self.column.status.backend;
        if !backend
            .capabilities(crate::provider::SignInWith::Account)
            .plan_limits
        {
            return false;
        }
        let asked = self.column.process.is_some()
            && self.request(ControlRequest::GetUsage, Request::Usage(backend));
        if asked {
            self.usage.for_backend_mut(backend).waiting += 1;
        }
        asked
    }

    /// Claude Code told the plan's limits, or couldn't: a turn waiting to hear when the limit
    /// resets goes on then, by the daemon's wake.
    pub(super) fn limits_reported(&mut self, report: Option<&UsageReport>) {
        if self.column.status.limit_wait == LimitWait::Asking {
            match report.and_then(reset_of_reached) {
                Some(reset) => {
                    let at = (reset + AFTER_RESET).max(Timestamp::now() + AFTER_RESET);
                    self.write(|process| {
                        process.wake(Some((
                            system_time(at),
                            CONTINUE_PROMPT,
                            WakeReason::UsageLimit,
                        )))
                    });
                    self.column.status.limit_wait = LimitWait::Until(at);
                    self.column.chat.info(format!(
                        "Continues when the limit resets ({}), with the window closed too. Esc cancels.",
                        crate::present::clock(at)
                    ));
                }
                None => {
                    self.column.status.limit_wait = LimitWait::Idle;
                    self.column.chat.info(format!(
                        "{} didn't say when the limit resets.",
                        self.column.status.backend.program()
                    ));
                }
            }
            self.view.scroll_to_end();
        }
        self.set_limit_reset();
    }

    /// Stops waiting for the limit to reset, as you don't want the turn to go on by itself.
    pub(super) fn cancel_limit_wait(&mut self) {
        self.column.status.limit_wait = LimitWait::Idle;
        self.write(|process| process.wake(None));
        self.column.chat.info("Won't continue on its own.");
        self.view.scroll_to_end();
    }

    /// Shows the wait of a session the daemon is to wake, as a window attaches to it.
    pub(super) fn waking(&mut self, at: SystemTime, why: WakeReason) {
        match why {
            WakeReason::UsageLimit => {
                self.column.status.limit_wait = LimitWait::Until(timestamp(at))
            }
        }
    }

    /// Counts the turn the daemon's wake started with `prompt`, as the window's own prompt
    /// would. The conversation shows that it went on, not the prompt.
    pub(super) fn woke(&mut self, why: WakeReason, prompt: PromptId) {
        match why {
            WakeReason::UsageLimit => {
                self.column.status.limit_wait = LimitWait::Idle;
                self.column.chat.info("Limit reset. Continuing.");
            }
        }
        self.column.status.turns.sent(prompt);
        self.column.status.doing = Doing::Starting;
        self.start_listening();
        self.view.scroll_to_end();
    }

    /// Sets the timer for the next time one of the bars' limits starts over.
    pub(super) fn set_limit_reset(&mut self) {
        let now = Timestamp::now();
        let limits = self.column.status.plan_limits().unwrap_or_default();
        let next = [limits.five_hour, limits.seven_day]
            .into_iter()
            .flatten()
            .filter_map(|limit| limit.resets_at)
            .map(|at| at + AFTER_RESET)
            .filter(|at| *at > now)
            .min();
        self.limit_reset.stop();
        let Some(at) = next else {
            return;
        };
        let wait = std::time::Duration::try_from(now.duration_until(at)).unwrap_or_default();
        self.limit_reset
            .start(wait, self.events.clone(), || Event::LimitReset);
    }

    /// Asks for the bars again once a limit resets. The timer fires once and is set again for
    /// the next reset.
    pub(super) fn limit_reset(&mut self) {
        self.limit_reset.stop();
        if !self.ask_limits() {
            self.set_limit_reset();
        }
    }
}

fn system_time(at: Timestamp) -> SystemTime {
    let since =
        std::time::Duration::try_from(at.duration_since(Timestamp::UNIX_EPOCH)).unwrap_or_default();
    SystemTime::UNIX_EPOCH + since
}

pub(super) fn timestamp(at: SystemTime) -> Timestamp {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|since| SignedDuration::try_from(since).ok())
        .and_then(|since| Timestamp::from_duration(since).ok())
        .unwrap_or(Timestamp::UNIX_EPOCH)
}

/// When the reached limits of the plan reset: the latest, as the turn needs all of them;
/// none if no limit is reached, or none says when.
fn reset_of_reached(report: &UsageReport) -> Option<Timestamp> {
    report
        .rate_limits
        .limits
        .iter()
        .filter(|limit| limit.percent >= 100.0)
        .filter_map(|limit| limit.resets_at)
        .max()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn report(limits: &serde_json::Value) -> UsageReport {
        serde_json::from_value(json!({ "rate_limits": { "limits": limits } }))
            .expect("a usage report")
    }

    #[test]
    fn a_turn_waits_for_the_last_reached_limit_to_reset() {
        let both = report(&json!([
            { "kind": "session", "percent": 100.0, "resets_at": "2026-11-13T18:30:00Z", "scope": null },
            { "kind": "weekly_all", "percent": 100.0, "resets_at": "2026-11-15T09:00:00Z", "scope": null },
            { "kind": "weekly_scoped", "percent": 40.0, "resets_at": "2026-11-16T09:00:00Z", "scope": null },
        ]));
        assert_eq!(
            reset_of_reached(&both),
            Some("2026-11-15T09:00:00Z".parse().expect("a time"))
        );
        let session = report(&json!([
            { "kind": "session", "percent": 100.0, "resets_at": "2026-11-13T18:30:00Z", "scope": null },
            { "kind": "weekly_all", "percent": 85.0, "resets_at": "2026-11-15T09:00:00Z", "scope": null },
        ]));
        assert_eq!(
            reset_of_reached(&session),
            Some("2026-11-13T18:30:00Z".parse().expect("a time"))
        );
        let none_reached = report(&json!([
            { "kind": "session", "percent": 99.0, "resets_at": "2026-11-13T18:30:00Z", "scope": null },
        ]));
        assert_eq!(reset_of_reached(&none_reached), None);
        let unsaid = report(&json!([
            { "kind": "session", "percent": 100.0, "resets_at": null, "scope": null },
        ]));
        assert_eq!(reset_of_reached(&unsaid), None);
    }
}
