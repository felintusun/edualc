//! Side questions (`/btw`): answered with the conversation's context, without joining it.

use serde_json::Value;

use super::{App, Request};
use crate::external::wire::{ControlRequest, SideAnswer, SideTurn};
use crate::present::Frontend;
use crate::provider::Resume;

#[derive(Debug, Default)]
pub struct SideChat {
    pub exchanges: Vec<Exchange>,
    pub view: SideView,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SideView {
    #[default]
    Hidden,
    Shown,
    /// Out of sight, but kept: a button brings it back, marked when an answer came meanwhile.
    Folded {
        unseen: bool,
    },
}

#[derive(Debug)]
pub struct Exchange {
    pub question: String,
    pub answer: Answer,
}

#[derive(Debug)]
pub enum Answer {
    Pending,
    /// The API asked to wait; the CLI tries again.
    Retrying,
    Answered(String),
    Failed(String),
}

impl SideChat {
    /// Returns the answered questions as Claude Code takes them for a follow-up.
    fn history(&self) -> Vec<SideTurn> {
        self.answered()
            .map(|(question, response)| SideTurn {
                question: question.to_owned(),
                response: response.to_owned(),
            })
            .collect()
    }

    fn answered(&self) -> impl Iterator<Item = (&str, &str)> {
        self.exchanges
            .iter()
            .filter_map(|exchange| match &exchange.answer {
                Answer::Answered(response) => Some((exchange.question.as_str(), response.as_str())),
                Answer::Pending | Answer::Retrying | Answer::Failed(_) => None,
            })
    }

    /// Writes what was asked and answered, for the conversation or a branch of it to take up.
    fn transcript(&self) -> String {
        let exchanges: Vec<String> = self
            .answered()
            .map(|(question, response)| format!("Q: {question}\nA: {response}"))
            .collect();
        format!(
            "I asked on the side while we worked:\n\n{}",
            exchanges.join("\n\n")
        )
    }

    pub fn has_answers(&self) -> bool {
        self.answered().next().is_some()
    }

    pub fn pending(&self) -> bool {
        self.exchanges
            .iter()
            .any(|exchange| matches!(exchange.answer, Answer::Pending | Answer::Retrying))
    }
}

impl<F: Frontend> App<F> {
    /// Asks `question` on the side; an empty one only opens the panel to type it there.
    pub(super) fn ask_side(&mut self, question: &str) {
        let question = question.trim();
        self.column.side.view = SideView::Shown;
        self.redraw.side = true;
        if question.is_empty() {
            self.view.focus_side();
            return;
        }
        if !self.column.status.capabilities().side_questions {
            self.column.side.exchanges.push(Exchange {
                question: question.to_owned(),
                answer: Answer::Failed(format!(
                    "{} doesn't support /btw side questions.",
                    self.column.status.backend.agent()
                )),
            });
            return;
        }
        if self.column.watch.is_some() {
            self.column.side.exchanges.push(Exchange {
                question: question.to_owned(),
                answer: Answer::Failed("Continue this session here to ask on the side.".into()),
            });
            return;
        }
        self.ensure_process();
        let index = self.column.side.exchanges.len();
        let request = ControlRequest::SideQuestion {
            question: question.to_owned(),
            history: self.column.side.history(),
        };
        let answer = if self.request(request, Request::Side(index)) {
            Answer::Pending
        } else {
            Answer::Failed(format!(
                "{} isn't running; send a message to start it.",
                self.column.status.backend.program()
            ))
        };
        self.column.side.exchanges.push(Exchange {
            question: question.to_owned(),
            answer,
        });
    }

    pub(super) fn side_answered(&mut self, index: usize, outcome: Result<Value, String>) {
        let answer = match super::answer_as::<SideAnswer>(outcome) {
            // The CLI's own notice ("No answer available"), not the model's answer.
            Ok(answer) if answer.synthetic => Answer::Failed(answer.response),
            Ok(answer) => Answer::Answered(answer.response),
            Err(error) => Answer::Failed(error.to_string()),
        };
        if let Some(exchange) = self.column.side.exchanges.get_mut(index) {
            exchange.answer = answer;
        }
        if let SideView::Folded { unseen } = &mut self.column.side.view {
            *unseen = true;
        }
        self.redraw.side = true;
    }

    pub(super) fn side_retrying(&mut self, index: usize) {
        if let Some(exchange) = self.column.side.exchanges.get_mut(index) {
            exchange.answer = Answer::Retrying;
            self.redraw.side = true;
        }
    }

    /// Folds the panel away, or brings it back (an empty one, if there was none).
    pub(super) fn toggle_side(&mut self) {
        self.column.side.view = match self.column.side.view {
            SideView::Shown => SideView::Folded { unseen: false },
            SideView::Hidden | SideView::Folded { .. } => SideView::Shown,
        };
        if self.column.side.view == SideView::Shown {
            self.view.focus_side();
        }
        self.redraw.side = true;
    }

    pub(super) fn dismiss_side(&mut self) {
        self.column.side = SideChat::default();
        self.redraw.side = true;
    }

    pub(super) fn copy_side(&mut self, index: usize) {
        if let Some(Exchange {
            answer: Answer::Answered(text),
            ..
        }) = self.column.side.exchanges.get(index)
        {
            self.view.copy(text);
        }
    }

    /// Puts the side questions and their answers into the draft, to send on with the
    /// conversation.
    pub(super) fn side_to_conversation(&mut self) {
        if !self.column.side.has_answers() {
            return;
        }
        self.view.append_draft(&self.column.side.transcript());
        self.view.focus_composer();
    }

    /// Branches the conversation into a new session that takes the side questions up, as the
    /// terminal's `/btw` does: the session so far stays as it was.
    pub(super) fn branch_side(&mut self) {
        let Some(id) = self.column.status.session_id.clone() else {
            self.fail("Nothing to branch yet.");
            return;
        };
        if !self.column.status.capabilities().side_questions
            || self.column.status.turns.under_way()
            || !self.column.side.has_answers()
        {
            return;
        }
        let first = self
            .column
            .side
            .exchanges
            .first()
            .map_or("", |exchange| exchange.question.as_str());
        let title = format!("btw: {}", crate::tools::truncate_chars(first, 72));
        let prompt = format!(
            "{}\n\nLet's continue from there.",
            self.column.side.transcript()
        );
        self.stop();
        self.column.status.session_id = None;
        self.column.status.title = Some(title);
        self.start(Some(Resume::Fork(id)));
        self.column.side = SideChat::default();
        self.redraw.side = true;
        self.redraw.sessions = true;
        self.send(&prompt);
    }

    /// Stops waiting for side answers, as the process that owed them stopped.
    pub(super) fn side_lost(&mut self) {
        let program = self.column.status.backend.program();
        for exchange in &mut self.column.side.exchanges {
            if matches!(exchange.answer, Answer::Pending | Answer::Retrying) {
                exchange.answer = Answer::Failed(format!("{program} stopped before answering."));
                self.redraw.side = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_ups_carry_the_answered_questions() {
        let side = SideChat {
            exchanges: vec![
                Exchange {
                    question: "Which number?".into(),
                    answer: Answer::Answered("42".into()),
                },
                Exchange {
                    question: "Lost?".into(),
                    answer: Answer::Failed("stopped".into()),
                },
            ],
            ..SideChat::default()
        };
        assert_eq!(
            side.history(),
            vec![SideTurn {
                question: "Which number?".into(),
                response: "42".into(),
            }]
        );
        assert!(side.transcript().ends_with("Q: Which number?\nA: 42"));
        assert!(!side.pending());
    }
}
