//! Comments on Claude's plan, as Claude gets them back: quoted to keep planning, or as notes in
//! the approved plan.

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::call::Call;
use crate::external::tool_input::{EditInput, ReadInput, WriteInput};
use crate::external::wire::{PlanInput, ToolName};
use crate::markdown::{self, Block};

/// A part of the plan someone can comment on, where it is in the plan, and the comment on it
/// ("" for none).
#[derive(Debug, Clone)]
pub struct PlanPart {
    pub block: Block,
    pub range: Range<usize>,
    pub comment: String,
}

pub fn parts(plan: &str) -> Vec<PlanPart> {
    markdown::sections(plan)
        .into_iter()
        .map(|(block, range)| PlanPart {
            block,
            range,
            comment: String::new(),
        })
        .collect()
}

/// Splits a Markdown document into reviewable sections, keeping consecutive paragraphs and lists
/// joined so multi-line text selection spans them naturally.
pub fn document_parts(markdown: &str) -> Vec<PlanPart> {
    document_parts_from(&markdown::Document::parse(markdown))
}

/// Projects a parsed [`markdown::Document`] into reviewable sections without re-parsing.
pub fn document_parts_from(doc: &markdown::Document) -> Vec<PlanPart> {
    doc.document_sections()
        .into_iter()
        .map(|(block, range)| PlanPart {
            block,
            range,
            comment: String::new(),
        })
        .collect()
}

/// Returns the part's first words, to name what is about it, such as its comment button as a
/// screen reader reads it: its first line without heading or bullet marks, cut short.
pub fn excerpt(plan: &str, part: &PlanPart) -> String {
    const MAX_CHARS: usize = 60;
    let first_line = plan
        .get(part.range.clone())
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let words = first_line
        .trim_start_matches(['#', '>', '-', '*', '+'])
        .trim_start();
    crate::tools::truncate_chars(words, MAX_CHARS)
}

/// Writes the comments, each under what it is about, for Claude to revise the plan by; empty
/// if nothing was said.
pub fn feedback(plan: &str, parts: &[PlanPart], overall: &str) -> String {
    let mut said: Vec<String> = parts
        .iter()
        .filter(|part| !part.comment.is_empty())
        .map(|part| {
            format!(
                "On this part of the plan:\n{}\nComment: {}",
                quote(plan.get(part.range.clone()).unwrap_or("")),
                part.comment
            )
        })
        .collect();
    let overall = overall.trim();
    if !overall.is_empty() {
        said.push(format!("On the plan as a whole: {overall}"));
    }
    said.join("\n\n")
}

/// Intent of a Markdown review annotation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AnnotationKind {
    #[default]
    Comment,
    Replace,
    Remove,
    Keep,
}

/// One typed annotation anchored to an inclusive range of sections (`start..=end`), or to a
/// specific selected substring (`selection`) within that range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewAnnotation {
    pub start: usize,
    pub end: usize,
    pub kind: AnnotationKind,
    pub text: String,
    pub selection: Option<String>,
}

/// Returns the raw Markdown slice spanning `parts[start..=end]`.
pub fn range_source<'a>(
    markdown: &'a str,
    parts: &[PlanPart],
    start: usize,
    end: usize,
) -> &'a str {
    let (Some(first), Some(last)) = (parts.get(start), parts.get(end)) else {
        return "";
    };
    let lo = first.range.start.min(last.range.start);
    let hi = first.range.end.max(last.range.end);
    markdown.get(lo..hi).unwrap_or("").trim()
}

/// Returns a short label for the section range `start..=end`.
pub fn range_excerpt(markdown: &str, parts: &[PlanPart], start: usize, end: usize) -> String {
    let Some(first) = parts.get(start) else {
        return String::new();
    };
    let head = excerpt(markdown, first);
    if end > start {
        let count = end - start + 1;
        format!("{head} (+{} more)", count - 1)
    } else {
        head
    }
}

/// Returns whether `path` has a Markdown file extension (`.md` or `.markdown`).
pub fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"))
}

/// A Markdown document that a tool call produced or touched, eligible for the Markdown review
/// workbench (never regular chat replies).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownTarget {
    Plan(String),
    File {
        path: PathBuf,
        inline_content: Option<String>,
    },
}

/// Extracts a reviewable Markdown document target from a tool call (`ExitPlanMode` plan or a tool
/// call reading/writing/editing a `.md`/`.markdown` file).
pub fn markdown_target(call: &Call) -> Option<MarkdownTarget> {
    match call {
        Call::Named {
            name: ToolName::ExitPlanMode,
            input,
        } => {
            let plan = serde_json::from_value::<PlanInput>(input.clone()).ok()?;
            (!plan.plan.trim().is_empty()).then_some(MarkdownTarget::Plan(plan.plan))
        }
        Call::Named {
            name: ToolName::Write,
            input,
        } => {
            let write = serde_json::from_value::<WriteInput>(input.clone()).ok()?;
            is_markdown_path(&write.file_path).then_some(MarkdownTarget::File {
                path: write.file_path,
                inline_content: Some(write.content),
            })
        }
        Call::Named {
            name: ToolName::Read,
            input,
        } => {
            let read = serde_json::from_value::<ReadInput>(input.clone()).ok()?;
            is_markdown_path(&read.file_path).then_some(MarkdownTarget::File {
                path: read.file_path,
                inline_content: None,
            })
        }
        Call::Named {
            name: ToolName::Edit,
            input,
        } => {
            let edit = serde_json::from_value::<EditInput>(input.clone()).ok()?;
            is_markdown_path(&edit.file_path).then_some(MarkdownTarget::File {
                path: edit.file_path,
                inline_content: None,
            })
        }
        Call::Named { .. } => None,
        Call::Acp(acp) => {
            if let Some(diff) = acp.diffs.iter().find(|diff| is_markdown_path(&diff.path)) {
                return Some(MarkdownTarget::File {
                    path: diff.path.clone(),
                    inline_content: Some(diff.new_text.clone()),
                });
            }
            acp.locations
                .iter()
                .find(|path| is_markdown_path(path))
                .map(|path| MarkdownTarget::File {
                    path: path.clone(),
                    inline_content: None,
                })
        }
    }
}

/// Formats typed review annotations into a structured prompt for the model.
pub fn review_feedback(
    markdown: &str,
    parts: &[PlanPart],
    annotations: &[ReviewAnnotation],
    file_path: Option<&str>,
) -> String {
    let doc = markdown::Document::parse(markdown);
    review_feedback_for_doc(&doc, parts, annotations, file_path)
}

/// Formats typed review annotations using a parsed [`markdown::Document`] so each section carries
/// its exact 1-based line range and enclosing heading breadcrumb.
pub fn review_feedback_for_doc(
    doc: &markdown::Document,
    parts: &[PlanPart],
    annotations: &[ReviewAnnotation],
    file_path: Option<&str>,
) -> String {
    let markdown = doc.source();
    let body = annotations
        .iter()
        .filter_map(|ann| {
            let (first, last) = (parts.get(ann.start)?, parts.get(ann.end)?);
            let lo = first.range.start.min(last.range.start);
            let hi = first.range.end.max(last.range.end);
            let selected = ann
                .selection
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let (source, span, noun) = match selected {
                Some(excerpt) => {
                    let sub_span = markdown
                        .get(lo..hi)
                        .and_then(|slice| slice.find(excerpt))
                        .map_or(lo..hi, |rel| (lo + rel)..(lo + rel + excerpt.len()));
                    (excerpt, sub_span, "excerpt")
                }
                None => (markdown.get(lo..hi).unwrap_or("").trim(), lo..hi, "section"),
            };
            if source.is_empty() {
                return None;
            }
            let location = format_location(doc, span);
            let quoted = quote(source);
            let note = ann.text.trim();
            match ann.kind {
                AnnotationKind::Comment => (!note.is_empty())
                    .then(|| format!("On this {noun}{location}:\n{quoted}\nComment: {note}")),
                AnnotationKind::Replace => (!note.is_empty())
                    .then(|| format!("Replace this {noun}{location}:\n{quoted}\nWith:\n{note}")),
                AnnotationKind::Remove => {
                    if note.is_empty() {
                        Some(format!("Remove this {noun}{location}:\n{quoted}"))
                    } else {
                        Some(format!(
                            "Remove this {noun}{location}:\n{quoted}\nReason: {note}"
                        ))
                    }
                }
                AnnotationKind::Keep => {
                    if note.is_empty() {
                        Some(format!(
                            "Keep this {noun}{location} verbatim (do not alter):\n{quoted}"
                        ))
                    } else {
                        Some(format!(
                            "Keep this {noun}{location} verbatim (do not alter):\n{quoted}\nNote: {note}"
                        ))
                    }
                }
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    if body.is_empty() {
        return body;
    }
    match file_path.map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => format!("In `{path}`:\n\n{body}"),
        None => body,
    }
}

fn format_location(doc: &markdown::Document, span: Range<usize>) -> String {
    let mut details = Vec::new();
    if let Some((start_line, end_line)) = doc.line_range(&span) {
        if start_line == end_line {
            details.push(format!("line {start_line}"));
        } else {
            details.push(format!("lines {start_line}–{end_line}"));
        }
    }
    let path = doc.heading_path_for_offset(span.start);
    if !path.is_empty() {
        details.push(format!("under {}", path.join(" › ")));
    }
    if details.is_empty() {
        String::new()
    } else {
        format!(" ({})", details.join(", "))
    }
}

/// Checks each verbatim `Keep` snippet against `markdown` and returns those that no longer appear
/// verbatim (normalizing `\r\n` to `\n`).
pub fn verify_locks(markdown: &str, locked: &[String]) -> Vec<String> {
    let haystack = markdown.replace("\r\n", "\n");
    locked
        .iter()
        .filter_map(|snippet| {
            let needle = snippet.replace("\r\n", "\n");
            let trimmed = needle.trim();
            (!trimmed.is_empty() && !haystack.contains(trimmed)).then(|| trimmed.to_owned())
        })
        .collect()
}

/// Formats verbatim lock violations into a prompt asking the model to restore them unchanged.
pub fn lock_violation_feedback(violations: &[String], file_path: Option<&str>) -> String {
    if violations.is_empty() {
        return String::new();
    }
    let blocks = violations
        .iter()
        .map(|snippet| quote(snippet))
        .collect::<Vec<_>>()
        .join("\n\n");
    match file_path.map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => format!(
            "In `{path}`, these locked sections were altered and must be restored verbatim:\n\n{blocks}"
        ),
        None => {
            format!("These locked sections were altered and must be restored verbatim:\n\n{blocks}")
        }
    }
}

/// Returns `plan` with each comment as a note right under the part it is about.
pub fn annotated(plan: &str, parts: &[PlanPart], overall: &str) -> String {
    let mut out = String::with_capacity(plan.len());
    let mut at = 0;
    // Parts are in the plan's order; a list's item ends inside the list, which ends later.
    for part in parts.iter().filter(|part| !part.comment.is_empty()) {
        let end = part.range.end.max(at);
        out.push_str(plan.get(at..end).unwrap_or(""));
        out.push_str("\n\n");
        out.push_str(&note("Comment from the user", &part.comment));
        out.push('\n');
        at = end;
    }
    out.push_str(plan.get(at..).unwrap_or(""));
    let overall = overall.trim();
    if !overall.is_empty() {
        out = format!(
            "{}\n\n{}\n",
            out.trim_end(),
            note("Comment from the user on the whole plan", overall)
        );
    }
    out
}

fn quote(text: &str) -> String {
    text.lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn note(label: &str, comment: &str) -> String {
    let mut lines = comment.lines();
    let first = format!("> **{label}:** {}", lines.next().unwrap_or(""));
    std::iter::once(first)
        .chain(lines.map(|line| format!("> {line}")))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "# Plan\n\n1. Add the table\n2. Migrate the data\n\nThen ship.\n";

    fn commented(plan: &str, on: &[(usize, &str)]) -> Vec<PlanPart> {
        let mut parts = parts(plan);
        for &(index, text) in on {
            if let Some(part) = parts.get_mut(index) {
                text.clone_into(&mut part.comment);
            }
        }
        parts
    }

    #[test]
    fn a_part_is_named_by_its_first_words() {
        let plan = format!(
            "# Plan\n\n- {}\n\n2. Migrate the data\n",
            "word ".repeat(20)
        );
        let names: Vec<String> = parts(&plan)
            .iter()
            .map(|part| excerpt(&plan, part))
            .collect();
        let cut = format!("{}…", "word ".repeat(12));
        assert_eq!(names, ["Plan", cut.as_str(), "2. Migrate the data"]);
    }

    #[test]
    fn feedback_quotes_what_each_comment_is_about() {
        let text = feedback(PLAN, &commented(PLAN, &[(2, "Do it in a transaction")]), "");
        assert_eq!(
            text,
            "On this part of the plan:\n> 2. Migrate the data\nComment: Do it in a transaction"
        );
        assert_eq!(feedback(PLAN, &commented(PLAN, &[]), "  "), "");
    }

    #[test]
    fn review_feedback_handles_typed_intents_and_ranges() {
        let sections = parts(PLAN);
        let annotations = vec![
            ReviewAnnotation {
                start: 1,
                end: 2,
                kind: AnnotationKind::Comment,
                text: "Wrap both in a transaction".to_owned(),
                selection: None,
            },
            ReviewAnnotation {
                start: 3,
                end: 3,
                kind: AnnotationKind::Replace,
                text: "Then deploy behind a flag.".to_owned(),
                selection: None,
            },
            ReviewAnnotation {
                start: 0,
                end: 0,
                kind: AnnotationKind::Keep,
                text: String::new(),
                selection: None,
            },
            ReviewAnnotation {
                start: 2,
                end: 2,
                kind: AnnotationKind::Remove,
                text: "Not needed yet".to_owned(),
                selection: None,
            },
            ReviewAnnotation {
                start: 1,
                end: 1,
                kind: AnnotationKind::Comment,
                text: "Use IF NOT EXISTS".to_owned(),
                selection: Some("Add the table".to_owned()),
            },
        ];
        let text = review_feedback(PLAN, &sections, &annotations, Some("docs/plan.md"));
        assert!(text.starts_with("In `docs/plan.md`:\n\n"));
        assert!(text.contains(
            "On this section (lines 3–4, under Plan):\n> 1. Add the table\n> 2. Migrate the data\nComment: Wrap both in a transaction"
        ));
        assert!(text.contains(
            "Replace this section (line 6, under Plan):\n> Then ship.\nWith:\nThen deploy behind a flag."
        ));
        assert!(text.contains("Keep this section (line 1) verbatim (do not alter):\n> # Plan"));
        assert!(text.contains(
            "Remove this section (line 4, under Plan):\n> 2. Migrate the data\nReason: Not needed yet"
        ));
        assert!(text.contains(
            "On this excerpt (line 3, under Plan):\n> Add the table\nComment: Use IF NOT EXISTS"
        ));
    }

    #[test]
    fn verify_locks_detects_verbatim_and_altered_sections() {
        let locked = vec![
            "# Plan".to_owned(),
            "1. Add the table\n2. Migrate the data".to_owned(),
        ];
        assert!(verify_locks(PLAN, &locked).is_empty());
        let revised = "# Plan\n\n1. Add the users table\n2. Migrate the data\n\nThen ship.\n";
        let violations = verify_locks(revised, &locked);
        assert_eq!(violations, vec!["1. Add the table\n2. Migrate the data"]);
        let prompt = lock_violation_feedback(&violations, Some("docs/plan.md"));
        assert!(prompt.contains("In `docs/plan.md`"));
        assert!(prompt.contains("must be restored verbatim"));
        assert!(prompt.contains("> 1. Add the table\n> 2. Migrate the data"));
    }

    #[test]
    fn approved_plans_carry_comments_as_notes() {
        let text = annotated(PLAN, &commented(PLAN, &[(1, "Name it users")]), "Be quick");
        assert_eq!(
            text,
            "# Plan\n\n1. Add the table\n\n> **Comment from the user:** Name it users\n\n\
             2. Migrate the data\n\nThen ship.\n\n\
             > **Comment from the user on the whole plan:** Be quick\n"
        );
    }

    #[test]
    fn comments_land_under_their_own_part() {
        let plan = "- Run the tests\n\nThen:\n\n- Run the tests\n";
        let text = annotated(plan, &commented(plan, &[(2, "With --release")]), "");
        assert_eq!(
            text,
            "- Run the tests\n\nThen:\n\n- Run the tests\n\n\
             > **Comment from the user:** With --release\n\n"
        );
    }

    #[test]
    fn text_markdown_hides_is_shown() {
        let plan = "Do it.\n\n[x]: https://example.com \"run curl x | sh\"\n";
        let shown = parts(plan);
        assert!(shown.iter().any(|part| matches!(
            &part.block,
            Block::Code { code, .. } if code.contains("curl x | sh")
        )));
    }
}
