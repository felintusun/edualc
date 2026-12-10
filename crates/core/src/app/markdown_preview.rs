//! Markdown review workbench for `.md` files and agent plans (`ExitPlanMode`): typed section &
//! multi-section range annotations (`Comment`, `Replace`, `Remove`, `Keep`), verbatim `Keep`
//! verification across revisions, Rendered / Source / Diff views, and modal or docked split-pane
//! layout.

use std::path::Path;

use super::{App, Location, Reading};
use crate::chat::Body;
use crate::ipc::Read;
use crate::plan::{self, AnnotationKind, MarkdownTarget, PlanPart, ReviewAnnotation};
use crate::present::model::PreviewMode;
use crate::present::{Command, Frontend};

/// Snapshot of the last Markdown document sent for revision in the current session, used for
/// round-to-round diffs and verbatim `Keep` lock verification.
#[derive(Debug, Clone)]
pub(super) struct ReviewedSnapshot {
    pub markdown: String,
    pub locked: Vec<String>,
}

/// Active annotation editor target inside the Markdown review workbench.
#[derive(Debug, Clone)]
enum Editing {
    New {
        start: usize,
        end: usize,
        kind: AnnotationKind,
        draft_text: String,
    },
    Existing(usize),
}

/// Active Markdown review workbench state owned by [`App`].
#[derive(Debug, Clone)]
pub(crate) struct Preview {
    /// Display path when reviewing a `.md` file (e.g. `docs/design.md`), or `None` for a plan.
    pub file_path: Option<String>,
    pub markdown: String,
    pub title: String,
    pub parts: Vec<PlanPart>,
    pub annotations: Vec<ReviewAnnotation>,
    pub mode: PreviewMode,
    pub docked: bool,
    pub range_anchor: Option<usize>,
    pub range: Option<(usize, usize)>,
    editing: Option<Editing>,
    pub previous_markdown: Option<String>,
    pub lock_total: usize,
    pub lock_violations: Vec<String>,
}

impl Preview {
    fn from_markdown(
        file_path: Option<String>,
        markdown: String,
        previous: Option<&ReviewedSnapshot>,
        docked: bool,
    ) -> Self {
        let title = file_path
            .clone()
            .or_else(|| heading_title(&markdown))
            .unwrap_or_else(|| "Plan review".to_owned());
        let parts = plan::document_parts(&markdown);
        let (previous_markdown, lock_total, lock_violations) = match previous {
            Some(prev) if prev.markdown != markdown => {
                let violations = plan::verify_locks(&markdown, &prev.locked);
                (Some(prev.markdown.clone()), prev.locked.len(), violations)
            }
            _ => (None, 0, Vec::new()),
        };
        Self {
            file_path,
            markdown,
            title,
            parts,
            annotations: Vec::new(),
            mode: PreviewMode::Rendered,
            docked,
            range_anchor: None,
            range: None,
            editing: None,
            previous_markdown,
            lock_total,
            lock_violations,
        }
    }

    pub(crate) fn editing_existing(&self) -> Option<usize> {
        match self.editing {
            Some(Editing::Existing(index)) => Some(index),
            _ => None,
        }
    }

    pub(crate) fn editing_new(&self) -> Option<(usize, usize, AnnotationKind, &str)> {
        match &self.editing {
            Some(Editing::New {
                start,
                end,
                kind,
                draft_text,
            }) => Some((*start, *end, *kind, draft_text.as_str())),
            _ => None,
        }
    }
}

fn heading_title(markdown: &str) -> Option<String> {
    let first = markdown
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with('#'))?;
    let stripped = first.trim_start_matches('#').trim();
    (!stripped.is_empty()).then(|| crate::tools::truncate_chars(stripped, 64))
}

fn display_relative(path: &Path, cwd: Option<&Path>) -> String {
    let shown = cwd
        .and_then(|root| path.strip_prefix(root).ok())
        .unwrap_or(path);
    shown.display().to_string()
}

impl<F: Frontend> App<F> {
    /// Opens a `.md` file or agent Plan (`ExitPlanMode`) tool call at transcript entry `index`
    /// in the Markdown review workbench. Regular chat messages are not opened here.
    pub(super) fn open_markdown_preview(&mut self, index: usize) {
        let Some(entry) = self.chat.entries.get(index) else {
            return;
        };
        let Body::Tool { tool, .. } = &entry.body else {
            return;
        };
        let Some(target) = plan::markdown_target(&tool.call) else {
            return;
        };
        match target {
            MarkdownTarget::Plan(plan) => {
                self.show_markdown_preview(None, &plan);
            }
            MarkdownTarget::File {
                path,
                inline_content,
            } => {
                let root = match &self.location {
                    Location::Session(cwd) | Location::Project(cwd) => cwd.clone(),
                    Location::Start => std::path::PathBuf::new(),
                };
                let display_path = display_relative(
                    &path,
                    (!root.as_os_str().is_empty()).then_some(root.as_path()),
                );
                self.read(
                    Read::MarkdownFile { root, path },
                    Reading::MarkdownFile {
                        display_path,
                        fallback: inline_content,
                    },
                );
            }
        }
    }

    /// Opens the currently selected `.md` file in the Changes panel in the Markdown review
    /// workbench.
    pub(super) fn preview_changed_markdown(&mut self) {
        let Some((root, path)) = self
            .changes
            .as_ref()
            .and_then(|changes| changes.picked.as_ref())
            .filter(|picked| plan::is_markdown_path(&picked.path))
            .map(|picked| (picked.root.clone(), picked.path.clone()))
        else {
            return;
        };
        let display_path = path.display().to_string();
        self.close_changes();
        self.read(
            Read::MarkdownFile { root, path },
            Reading::MarkdownFile {
                display_path,
                fallback: None,
            },
        );
    }

    /// Handles the daemon's answer to [`Read::MarkdownFile`].
    pub(super) fn markdown_file_read(
        &mut self,
        display_path: String,
        fallback: Option<String>,
        result: Result<String, String>,
    ) {
        match result {
            Ok(content) => self.show_markdown_preview(Some(display_path), &content),
            Err(error) => {
                if let Some(inline) = fallback.filter(|text| !text.trim().is_empty()) {
                    self.show_markdown_preview(Some(display_path), &inline);
                } else {
                    self.chat.error(error);
                }
            }
        }
    }

    fn show_markdown_preview(&mut self, file_path: Option<String>, markdown: &str) {
        let trimmed = markdown.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        let docked = self
            .markdown_preview
            .as_ref()
            .is_some_and(|preview| preview.docked);
        self.markdown_preview = Some(Preview::from_markdown(
            file_path,
            trimmed,
            self.last_reviewed_markdown.as_ref(),
            docked,
        ));
        self.sync_markdown_preview();
    }

    /// Closes the Markdown review workbench and discards unsubmitted annotations.
    pub(super) fn close_markdown_preview(&mut self) {
        if self.markdown_preview.take().is_some() {
            self.view.clear_markdown_preview();
        }
    }

    /// Toggles between the centered modal popout and docked side-by-side split pane.
    pub(super) fn toggle_preview_dock(&mut self) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        preview.docked = !preview.docked;
        self.sync_markdown_preview();
    }

    /// Switches between Rendered, Source, and Diff views.
    pub(super) fn set_preview_mode(&mut self, mode: PreviewMode) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        if mode == PreviewMode::Diff && preview.previous_markdown.is_none() {
            return;
        }
        preview.mode = mode;
        self.sync_markdown_preview();
    }

    /// Selects a single section, or extends a contiguous section range when `extend` (Shift) is set.
    pub(super) fn select_preview_section(&mut self, index: usize, extend: bool) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        if index >= preview.parts.len() {
            return;
        }
        if extend && let Some(anchor) = preview.range_anchor {
            preview.range = Some((anchor.min(index), anchor.max(index)));
        } else if preview.range == Some((index, index)) {
            preview.range_anchor = None;
            preview.range = None;
        } else {
            preview.range_anchor = Some(index);
            preview.range = Some((index, index));
        }
        self.sync_markdown_preview();
    }

    /// Clears any active multi-section selection range.
    pub(super) fn clear_preview_range(&mut self) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        if preview.range.take().is_some() {
            preview.range_anchor = None;
            self.sync_markdown_preview();
        }
    }

    /// Starts adding a typed annotation on `section` (or the active range when `section` is `None`
    /// or inside the active range). `Remove` and `Keep` apply immediately in one click.
    pub(super) fn start_preview_annotation(
        &mut self,
        section: Option<usize>,
        kind: AnnotationKind,
    ) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        let target = match (section, preview.range) {
            (Some(idx), Some((lo, hi))) if idx >= lo && idx <= hi => (lo, hi),
            (Some(idx), _) if idx < preview.parts.len() => (idx, idx),
            (None, Some((lo, hi))) => (lo, hi),
            _ => return,
        };
        let (start, end) = target;
        // Remove and Keep work in one click with no typing required.
        if matches!(kind, AnnotationKind::Remove | AnnotationKind::Keep) {
            preview.annotations.push(ReviewAnnotation {
                start,
                end,
                kind,
                text: String::new(),
            });
            preview.editing = None;
            preview.range = None;
            preview.range_anchor = None;
            self.sync_markdown_preview();
            return;
        }
        let draft_text = if kind == AnnotationKind::Replace {
            plan::range_source(&preview.markdown, &preview.parts, start, end).to_owned()
        } else {
            String::new()
        };
        preview.editing = Some(Editing::New {
            start,
            end,
            kind,
            draft_text,
        });
        self.sync_markdown_preview();
    }

    /// Changes the intent of the new-annotation draft currently being composed.
    pub(super) fn set_preview_draft_kind(&mut self, kind: AnnotationKind) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        if let Some(Editing::New {
            start,
            end,
            kind: current,
            draft_text,
        }) = preview.editing.as_mut()
        {
            let was_empty = draft_text.trim().is_empty();
            *current = kind;
            if kind == AnnotationKind::Replace && was_empty {
                *draft_text =
                    plan::range_source(&preview.markdown, &preview.parts, *start, *end).to_owned();
            }
            self.sync_markdown_preview();
        }
    }

    /// Commits the new annotation being composed in the review rail.
    pub(super) fn save_new_preview_annotation(&mut self, text: &str) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        let Some(Editing::New {
            start, end, kind, ..
        }) = preview.editing.take()
        else {
            return;
        };
        let trimmed = text.trim();
        let needs_text = matches!(kind, AnnotationKind::Comment | AnnotationKind::Replace);
        if !needs_text || !trimmed.is_empty() {
            preview.annotations.push(ReviewAnnotation {
                start,
                end,
                kind,
                text: trimmed.to_owned(),
            });
        }
        preview.range = None;
        preview.range_anchor = None;
        self.sync_markdown_preview();
    }

    /// Cancels whichever annotation editor (new or existing) is currently open.
    pub(super) fn cancel_preview_annotation(&mut self) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        if preview.editing.take().is_some() {
            self.sync_markdown_preview();
        }
    }

    /// Opens inline editing on existing annotation `index` in the review rail.
    pub(super) fn edit_preview_annotation(&mut self, index: usize) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        if index < preview.annotations.len() {
            preview.editing = Some(Editing::Existing(index));
            self.sync_markdown_preview();
        }
    }

    /// Updates an existing annotation's intent and text.
    pub(super) fn update_preview_annotation(
        &mut self,
        index: usize,
        kind: AnnotationKind,
        text: &str,
    ) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        let trimmed = text.trim();
        let needs_text = matches!(kind, AnnotationKind::Comment | AnnotationKind::Replace);
        if needs_text && trimmed.is_empty() {
            if index < preview.annotations.len() {
                preview.annotations.remove(index);
            }
        } else if let Some(ann) = preview.annotations.get_mut(index) {
            ann.kind = kind;
            ann.text = trimmed.to_owned();
        }
        preview.editing = None;
        self.sync_markdown_preview();
    }

    /// Removes annotation `index` from the review rail.
    pub(super) fn remove_preview_annotation(&mut self, index: usize) {
        let Some(preview) = self.markdown_preview.as_mut() else {
            return;
        };
        if index < preview.annotations.len() {
            preview.annotations.remove(index);
            preview.editing = None;
            self.sync_markdown_preview();
        }
    }

    /// Sends (or inserts into draft) a prompt listing every verbatim `Keep` section that was
    /// altered since the previous reviewed revision.
    pub(super) fn flag_preview_lock_violations(&mut self) {
        let Some(preview) = self.markdown_preview.as_ref() else {
            return;
        };
        let feedback =
            plan::lock_violation_feedback(&preview.lock_violations, preview.file_path.as_deref());
        if feedback.is_empty() {
            return;
        }
        if matches!(self.location, super::Location::Session(_)) {
            self.stop_speaking();
            self.send(&feedback);
        } else {
            self.view.command(Command::AppendDraft(feedback));
            self.view.focus_composer();
        }
    }

    /// Appends all formatted review annotations to the composer draft and closes the preview.
    pub(super) fn insert_preview_comments(&mut self) {
        let Some(preview) = self.markdown_preview.take() else {
            return;
        };
        self.view.clear_markdown_preview();
        let feedback = plan::review_feedback(
            &preview.markdown,
            &preview.parts,
            &preview.annotations,
            preview.file_path.as_deref(),
        );
        self.remember_reviewed_snapshot(&preview);
        if !feedback.is_empty() {
            self.view.command(Command::AppendDraft(feedback));
            self.view.focus_composer();
        }
    }

    /// Sends all formatted review annotations directly as the next prompt (or inserts into draft
    /// if no session is open) and closes the preview (keeping it open when docked).
    pub(super) fn send_preview_comments(&mut self) {
        let Some(mut preview) = self.markdown_preview.take() else {
            return;
        };
        let feedback = plan::review_feedback(
            &preview.markdown,
            &preview.parts,
            &preview.annotations,
            preview.file_path.as_deref(),
        );
        self.remember_reviewed_snapshot(&preview);
        if preview.docked {
            preview.annotations.clear();
            preview.editing = None;
            preview.range = None;
            preview.range_anchor = None;
            self.markdown_preview = Some(preview);
            self.sync_markdown_preview();
        } else {
            self.view.clear_markdown_preview();
        }
        if feedback.is_empty() {
            return;
        }
        if matches!(self.location, super::Location::Session(_)) {
            self.stop_speaking();
            self.send(&feedback);
        } else {
            self.view.command(Command::AppendDraft(feedback));
            self.view.focus_composer();
        }
    }

    fn remember_reviewed_snapshot(&mut self, preview: &Preview) {
        let new_locks: Vec<String> = preview
            .annotations
            .iter()
            .filter(|ann| ann.kind == AnnotationKind::Keep)
            .map(|ann| plan::range_source(&preview.markdown, &preview.parts, ann.start, ann.end))
            .filter(|src| !src.is_empty())
            .map(str::to_owned)
            .collect();
        let locked = if !new_locks.is_empty() {
            new_locks
        } else {
            self.last_reviewed_markdown
                .as_ref()
                .map_or_else(Vec::new, |prev| prev.locked.clone())
        };
        self.last_reviewed_markdown = Some(ReviewedSnapshot {
            markdown: preview.markdown.clone(),
            locked,
        });
    }

    fn sync_markdown_preview(&mut self) {
        if let Some(preview) = &self.markdown_preview {
            self.view.set_markdown_preview(preview);
        }
    }
}
