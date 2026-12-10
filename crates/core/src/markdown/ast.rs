//! Flat-arena Markdown AST built on `pulldown-cmark` with exact UTF-8 byte source spans.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, MetadataBlockKind, Options, Parser, Tag, TagEnd};

use super::{
    BEFORE_PARAGRAPH_IN_SLINT, BETWEEN, Block, Part, Table, TableParse, accepted, heading_text,
    trimmed, unquote, with_task_boxes,
};

/// Handle to a [`Node`] inside a [`Document`]'s flat arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(usize);

impl NodeId {
    /// Returns the node's arena index.
    pub fn as_usize(self) -> usize {
        self.0
    }
}

/// 1-based line and column in a [`Document`]'s source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCol {
    pub line: usize,
    pub column: usize,
}

/// Syntax used for a document's frontmatter block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontmatterKind {
    Yaml,
    Toml,
}

/// Checkbox state and exact source span of a GFM task-list marker (`[ ]` or `[x]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskState {
    pub checked: bool,
    pub marker_span: Range<usize>,
}

/// Semantic kind of a [`Node`] in a Markdown [`Document`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Document,
    Frontmatter {
        kind: FrontmatterKind,
    },
    Heading {
        level: u8,
        text: String,
    },
    Paragraph,
    List {
        ordered: Option<u64>,
    },
    ListItem {
        task: Option<TaskState>,
    },
    BlockQuote,
    CodeBlock {
        lang: String,
        code: String,
        fenced: bool,
    },
    Table(Table),
    Rule,
    HtmlBlock,
    /// Non-blank source between top-level blocks that Markdown hides (such as link definitions).
    Hidden,
}

/// One node in a [`Document`]'s flat arena.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub span: Range<usize>,
    pub kind: NodeKind,
}

/// A heading in a [`Document`], together with the byte span of the section it introduces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadingEntry {
    pub id: NodeId,
    pub level: u8,
    pub text: String,
    pub span: Range<usize>,
    /// From the heading's start up to the next heading of equal or higher level (or end of file).
    pub section_span: Range<usize>,
}

/// A parsed Markdown document backed by a flat arena of [`Node`]s with exact byte spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    source: String,
    nodes: Vec<Node>,
    line_starts: Vec<usize>,
    task_markers: Vec<(Range<usize>, bool)>,
}

impl Document {
    /// Parses `source` into a flat-arena AST preserving exact UTF-8 byte spans.
    pub fn parse(source: &str) -> Self {
        let mut options = Options::empty();
        options.insert(Options::ENABLE_TABLES);
        options.insert(Options::ENABLE_STRIKETHROUGH);
        options.insert(Options::ENABLE_TASKLISTS);
        options.insert(Options::ENABLE_YAML_STYLE_METADATA_BLOCKS);
        options.insert(Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS);

        let line_starts = compute_line_starts(source);
        let mut nodes = vec![Node {
            id: NodeId(0),
            parent: None,
            children: Vec::new(),
            span: 0..source.len(),
            kind: NodeKind::Document,
        }];
        let mut stack: Vec<NodeId> = vec![NodeId(0)];
        let mut task_markers: Vec<(Range<usize>, bool)> = Vec::new();
        let mut active_code: Option<(NodeId, String)> = None;
        let mut active_table: Option<(NodeId, TableParse)> = None;
        let mut shown_to = 0usize;

        for (event, raw_range) in Parser::new_ext(source, options).into_offset_iter() {
            let range = trimmed(source, &raw_range);
            let at_top_level = stack.len() == 1;
            match event {
                Event::Start(tag) => {
                    if at_top_level {
                        push_hidden_gap(source, &mut nodes, shown_to..range.start);
                        shown_to = shown_to.max(range.end);
                    }
                    if let Some((_, table)) = active_table.as_mut() {
                        match tag {
                            Tag::TableHead | Tag::TableRow => table.start_row(),
                            Tag::TableCell => {
                                table.start_cell(source.get(range).unwrap_or(""));
                            }
                            Tag::Paragraph
                            | Tag::Heading { .. }
                            | Tag::BlockQuote(_)
                            | Tag::CodeBlock(_)
                            | Tag::HtmlBlock
                            | Tag::List(_)
                            | Tag::Item
                            | Tag::FootnoteDefinition(_)
                            | Tag::DefinitionList
                            | Tag::DefinitionListTitle
                            | Tag::DefinitionListDefinition
                            | Tag::Table(_)
                            | Tag::Emphasis
                            | Tag::Strong
                            | Tag::Strikethrough
                            | Tag::Superscript
                            | Tag::Subscript
                            | Tag::Link { .. }
                            | Tag::Image { .. }
                            | Tag::MetadataBlock(_) => {}
                        }
                        continue;
                    }
                    let kind = match tag {
                        Tag::MetadataBlock(kind) => Some(NodeKind::Frontmatter {
                            kind: match kind {
                                MetadataBlockKind::YamlStyle => FrontmatterKind::Yaml,
                                MetadataBlockKind::PlusesStyle => FrontmatterKind::Toml,
                            },
                        }),
                        Tag::Heading { level, .. } => {
                            let slice = source.get(range.clone()).unwrap_or("");
                            Some(NodeKind::Heading {
                                level: level as u8,
                                text: heading_text(slice),
                            })
                        }
                        Tag::Paragraph => Some(NodeKind::Paragraph),
                        Tag::List(ordered) => Some(NodeKind::List { ordered }),
                        Tag::Item => Some(NodeKind::ListItem { task: None }),
                        Tag::BlockQuote(_) => Some(NodeKind::BlockQuote),
                        Tag::CodeBlock(kind) => {
                            let (lang, fenced) = match kind {
                                CodeBlockKind::Fenced(info) => (
                                    info.split_whitespace().next().unwrap_or("").to_owned(),
                                    true,
                                ),
                                CodeBlockKind::Indented => (String::new(), false),
                            };
                            Some(NodeKind::CodeBlock {
                                lang,
                                code: String::new(),
                                fenced,
                            })
                        }
                        Tag::Table(_) => Some(NodeKind::Table(Table {
                            rows: Vec::new(),
                            longest_cell_chars: Vec::new(),
                            source: String::new(),
                        })),
                        Tag::HtmlBlock => Some(NodeKind::HtmlBlock),
                        // Inline and secondary tags live inside their block's source span.
                        Tag::FootnoteDefinition(_)
                        | Tag::DefinitionList
                        | Tag::DefinitionListTitle
                        | Tag::DefinitionListDefinition
                        | Tag::TableHead
                        | Tag::TableRow
                        | Tag::TableCell
                        | Tag::Emphasis
                        | Tag::Strong
                        | Tag::Strikethrough
                        | Tag::Superscript
                        | Tag::Subscript
                        | Tag::Link { .. }
                        | Tag::Image { .. } => None,
                    };
                    if let Some(kind) = kind {
                        let parent = stack.last().copied().unwrap_or(NodeId(0));
                        let is_code = matches!(kind, NodeKind::CodeBlock { .. });
                        let is_table = matches!(kind, NodeKind::Table(_));
                        let id = push_node(&mut nodes, parent, range, kind);
                        stack.push(id);
                        if is_code {
                            active_code = Some((id, String::new()));
                        } else if is_table {
                            active_table = Some((id, TableParse::default()));
                        }
                    }
                }
                Event::End(end) => {
                    if let Some((table_id, table)) = active_table.as_mut() {
                        match end {
                            TagEnd::TableCell => {
                                table.end_cell();
                                continue;
                            }
                            TagEnd::Table => {
                                let table_id = *table_id;
                                if let Some((_, finished)) = active_table.take() {
                                    let table_source = nodes
                                        .get(table_id.0)
                                        .and_then(|node| source.get(node.span.clone()))
                                        .unwrap_or("")
                                        .to_owned();
                                    let built = finished.finish(table_source);
                                    if let Some(node) = nodes.get_mut(table_id.0) {
                                        node.kind = NodeKind::Table(built);
                                    }
                                }
                                if stack.len() > 1 {
                                    stack.pop();
                                }
                                continue;
                            }
                            TagEnd::TableHead
                            | TagEnd::TableRow
                            | TagEnd::Paragraph
                            | TagEnd::Heading(_)
                            | TagEnd::BlockQuote(_)
                            | TagEnd::CodeBlock
                            | TagEnd::HtmlBlock
                            | TagEnd::List(_)
                            | TagEnd::Item
                            | TagEnd::FootnoteDefinition
                            | TagEnd::DefinitionList
                            | TagEnd::DefinitionListTitle
                            | TagEnd::DefinitionListDefinition
                            | TagEnd::Emphasis
                            | TagEnd::Strong
                            | TagEnd::Strikethrough
                            | TagEnd::Superscript
                            | TagEnd::Subscript
                            | TagEnd::Link
                            | TagEnd::Image
                            | TagEnd::MetadataBlock(_) => continue,
                        }
                    }
                    let closes_block = matches!(
                        end,
                        TagEnd::MetadataBlock(_)
                            | TagEnd::Heading(_)
                            | TagEnd::Paragraph
                            | TagEnd::List(_)
                            | TagEnd::Item
                            | TagEnd::BlockQuote(_)
                            | TagEnd::CodeBlock
                            | TagEnd::Table
                            | TagEnd::HtmlBlock
                    );
                    if closes_block && stack.len() > 1 {
                        let popped = stack.pop();
                        if matches!(end, TagEnd::CodeBlock)
                            && let Some((code_id, text)) = active_code.take()
                            && popped == Some(code_id)
                            && let Some(node) = nodes.get_mut(code_id.0)
                            && let NodeKind::CodeBlock { code, .. } = &mut node.kind
                        {
                            *code = text.strip_suffix('\n').unwrap_or(&text).to_owned();
                        }
                    }
                }
                Event::Text(text) => {
                    if let Some((_, code)) = active_code.as_mut() {
                        code.push_str(&text);
                    } else if let Some((_, table)) = active_table.as_mut() {
                        table.count(&text);
                    }
                }
                Event::Code(text) => {
                    if let Some((_, table)) = active_table.as_mut() {
                        table.count(&text);
                    }
                }
                Event::TaskListMarker(checked) => {
                    task_markers.push((range.clone(), checked));
                    if let Some(item_id) = stack.iter().rev().copied().find(|&id| {
                        nodes
                            .get(id.0)
                            .is_some_and(|node| matches!(node.kind, NodeKind::ListItem { .. }))
                    }) && let Some(node) = nodes.get_mut(item_id.0)
                        && let NodeKind::ListItem { task } = &mut node.kind
                    {
                        *task = Some(TaskState {
                            checked,
                            marker_span: range,
                        });
                    }
                }
                Event::Rule => {
                    if at_top_level {
                        push_hidden_gap(source, &mut nodes, shown_to..range.start);
                        shown_to = shown_to.max(range.end);
                    }
                    let parent = stack.last().copied().unwrap_or(NodeId(0));
                    push_node(&mut nodes, parent, range, NodeKind::Rule);
                }
                Event::Html(_) | Event::InlineHtml(_) => {
                    if at_top_level {
                        push_hidden_gap(source, &mut nodes, shown_to..range.start);
                        shown_to = shown_to.max(range.end);
                        let parent = stack.last().copied().unwrap_or(NodeId(0));
                        push_node(&mut nodes, parent, range, NodeKind::HtmlBlock);
                    }
                }
                Event::InlineMath(_)
                | Event::DisplayMath(_)
                | Event::FootnoteReference(_)
                | Event::SoftBreak
                | Event::HardBreak => {}
            }
        }
        push_hidden_gap(source, &mut nodes, shown_to..source.len());

        Self {
            source: source.to_owned(),
            nodes,
            line_starts,
            task_markers,
        }
    }

    /// Returns the original Markdown source text.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Returns the root [`NodeKind::Document`] handle.
    pub fn root(&self) -> NodeId {
        NodeId(0)
    }

    /// Returns the [`Node`] for `id`, if valid.
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id.0)
    }

    /// Returns all nodes in the arena in pre-order allocation order.
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Returns the top-level block handles directly under [`Self::root`].
    pub fn top_level(&self) -> &[NodeId] {
        self.nodes
            .first()
            .map_or(&[], |root| root.children.as_slice())
    }

    /// Returns the exact Markdown source substring covered by `id`.
    pub fn slice(&self, id: NodeId) -> &str {
        self.node(id)
            .and_then(|node| self.source.get(node.span.clone()))
            .unwrap_or("")
    }

    /// Converts a UTF-8 byte offset into a 1-based [`LineCol`].
    pub fn line_col(&self, byte_offset: usize) -> LineCol {
        let clamped = byte_offset.min(self.source.len());
        let line_idx = self
            .line_starts
            .partition_point(|&start| start <= clamped)
            .saturating_sub(1);
        let line_start = self.line_starts.get(line_idx).copied().unwrap_or(0);
        let column = self
            .source
            .get(line_start..clamped)
            .map_or(1, |prefix| prefix.chars().count() + 1);
        LineCol {
            line: line_idx + 1,
            column,
        }
    }

    /// Returns the 1-based inclusive `(start_line, end_line)` covered by `span`.
    pub fn line_range(&self, span: &Range<usize>) -> Option<(usize, usize)> {
        if span.start > self.source.len() || span.start > span.end {
            return None;
        }
        let start = self.line_col(span.start).line;
        let end_offset = if span.end > span.start {
            span.end.saturating_sub(1)
        } else {
            span.start
        };
        let end = self.line_col(end_offset).line;
        Some((start, end.max(start)))
    }

    /// Returns the text of the first heading in the document, ignoring `#` lines inside code blocks.
    pub fn title(&self) -> Option<String> {
        self.top_level().iter().find_map(|&id| {
            let node = self.node(id)?;
            match &node.kind {
                NodeKind::Heading { text, .. } if !text.trim().is_empty() => {
                    Some(text.trim().to_owned())
                }
                NodeKind::Document
                | NodeKind::Frontmatter { .. }
                | NodeKind::Heading { .. }
                | NodeKind::Paragraph
                | NodeKind::List { .. }
                | NodeKind::ListItem { .. }
                | NodeKind::BlockQuote
                | NodeKind::CodeBlock { .. }
                | NodeKind::Table(_)
                | NodeKind::Rule
                | NodeKind::HtmlBlock
                | NodeKind::Hidden => None,
            }
        })
    }

    /// Returns all top-level headings in document order, each with the byte span of its section.
    pub fn headings(&self) -> Vec<HeadingEntry> {
        let mut raw: Vec<(NodeId, u8, String, Range<usize>)> = self
            .top_level()
            .iter()
            .filter_map(|&id| {
                let node = self.node(id)?;
                match &node.kind {
                    NodeKind::Heading { level, text } => {
                        Some((id, *level, text.clone(), node.span.clone()))
                    }
                    NodeKind::Document
                    | NodeKind::Frontmatter { .. }
                    | NodeKind::Paragraph
                    | NodeKind::List { .. }
                    | NodeKind::ListItem { .. }
                    | NodeKind::BlockQuote
                    | NodeKind::CodeBlock { .. }
                    | NodeKind::Table(_)
                    | NodeKind::Rule
                    | NodeKind::HtmlBlock
                    | NodeKind::Hidden => None,
                }
            })
            .collect();

        let len = raw.len();
        let mut out = Vec::with_capacity(len);
        for index in 0..len {
            let Some((id, level, text, span)) = raw.get(index).cloned() else {
                continue;
            };
            let section_end = raw
                .get(index + 1..)
                .and_then(|rest| {
                    rest.iter()
                        .find(|(_, next_level, _, _)| *next_level <= level)
                        .map(|(_, _, _, next_span)| next_span.start)
                })
                .unwrap_or(self.source.len());
            out.push(HeadingEntry {
                id,
                level,
                text,
                section_span: span.start..section_end.max(span.end),
                span,
            });
        }
        raw.clear();
        out
    }

    /// Returns the nested heading breadcrumb enclosing `byte_offset` (for example,
    /// `["Token-Bucket Rate Limiter", "Configuration"]`).
    pub fn heading_path_for_offset(&self, byte_offset: usize) -> Vec<String> {
        let mut active: Vec<(u8, String)> = Vec::new();
        for &id in self.top_level() {
            let Some(node) = self.node(id) else {
                continue;
            };
            if node.span.start > byte_offset {
                break;
            }
            if let NodeKind::Heading { level, text } = &node.kind {
                // If the offset lands on the heading itself, include its parents (and not itself
                // twice) by stopping before pushing if it starts at the exact offset.
                while active.last().is_some_and(|(lvl, _)| *lvl >= *level) {
                    active.pop();
                }
                if node.span.start < byte_offset && !text.trim().is_empty() {
                    active.push((*level, text.trim().to_owned()));
                }
            }
        }
        active.into_iter().map(|(_, text)| text).collect()
    }

    /// Returns a copy of the source with the task-list checkbox on `item` toggled (`[ ]` ↔ `[x]`),
    /// or `None` if `item` is not a task-list item.
    pub fn toggle_task(&self, item: NodeId) -> Option<String> {
        let node = self.node(item)?;
        let NodeKind::ListItem {
            task:
                Some(TaskState {
                    checked,
                    marker_span,
                }),
        } = &node.kind
        else {
            return None;
        };
        let prefix = self.source.get(..marker_span.start)?;
        let suffix = self.source.get(marker_span.end..)?;
        let replacement = if *checked { "[ ]" } else { "[x]" };
        Some(format!("{prefix}{replacement}{suffix}"))
    }

    /// Projects the AST into reviewable sections, joining consecutive paragraphs and lists so
    /// multi-line text selection spans them naturally in Slint while keeping headings, code blocks,
    /// tables, quotes, rules, frontmatter, and hidden blocks distinct.
    pub fn document_sections(&self) -> Vec<(Block, Range<usize>)> {
        let mut out = Vec::new();
        let mut run: Option<(String, Range<usize>)> = None;

        let flush_run = |run: &mut Option<(String, Range<usize>)>,
                         out: &mut Vec<(Block, Range<usize>)>| {
            if let Some((text, range)) = run.take() {
                out.push((Block::Text(text), range));
            }
        };

        for &id in self.top_level() {
            let Some(node) = self.node(id) else {
                continue;
            };
            let range = node.span.clone();
            let part = self.node_to_part(node);
            match part {
                Part::Paragraph(source)
                    if accepted(&format!("{BEFORE_PARAGRAPH_IN_SLINT}{source}")) =>
                {
                    match &mut run {
                        Some((joined, span)) => {
                            joined.push_str(BETWEEN);
                            joined.push_str(&source);
                            span.end = span.end.max(range.end);
                        }
                        None => run = Some((source, range)),
                    }
                }
                Part::List(source) if accepted(&source) => match &mut run {
                    Some((joined, span)) => {
                        joined.push_str(BETWEEN);
                        joined.push_str(&source);
                        span.end = span.end.max(range.end);
                    }
                    None => run = Some((source, range)),
                },
                part @ (Part::Paragraph(_) | Part::List(_) | Part::Shown(_)) => {
                    flush_run(&mut run, &mut out);
                    out.push((part.into_block(), range));
                }
            }
        }
        flush_run(&mut run, &mut out);
        out
    }

    fn node_to_part(&self, node: &Node) -> Part {
        let raw = self.source.get(node.span.clone()).unwrap_or("");
        match &node.kind {
            NodeKind::Paragraph => Part::Paragraph(raw.to_owned()),
            NodeKind::List { .. } => {
                let text = with_task_boxes(&self.source, &node.span, &self.task_markers)
                    .unwrap_or_else(|| raw.to_owned());
                Part::List(text)
            }
            NodeKind::Heading { level, text } => Part::Shown(Block::Heading(*level, text.clone())),
            NodeKind::BlockQuote => Part::Shown(Block::Quote(unquote(raw))),
            NodeKind::CodeBlock { lang, code, .. } => Part::Shown(Block::Code {
                lang: lang.clone(),
                code: code.clone(),
            }),
            NodeKind::Table(table) => Part::Shown(Block::Table(table.clone())),
            NodeKind::Rule => Part::Shown(Block::Rule),
            NodeKind::Frontmatter { kind } => Part::Shown(Block::Code {
                lang: match kind {
                    FrontmatterKind::Yaml => "yaml".to_owned(),
                    FrontmatterKind::Toml => "toml".to_owned(),
                },
                code: raw.to_owned(),
            }),
            NodeKind::Hidden => Part::Shown(Block::Code {
                lang: "hidden by Markdown".to_owned(),
                code: raw.trim().to_owned(),
            }),
            NodeKind::HtmlBlock | NodeKind::Document | NodeKind::ListItem { .. } => {
                Part::Shown(Block::Text(raw.to_owned()))
            }
        }
    }
}

fn push_node(nodes: &mut Vec<Node>, parent: NodeId, span: Range<usize>, kind: NodeKind) -> NodeId {
    let id = NodeId(nodes.len());
    nodes.push(Node {
        id,
        parent: Some(parent),
        children: Vec::new(),
        span,
        kind,
    });
    if let Some(parent_node) = nodes.get_mut(parent.0) {
        parent_node.children.push(id);
    }
    id
}

fn push_hidden_gap(source: &str, nodes: &mut Vec<Node>, between: Range<usize>) {
    if between.start >= between.end {
        return;
    }
    let Some(text) = source.get(between.clone()) else {
        return;
    };
    if !text.trim().is_empty() {
        push_node(nodes, NodeId(0), between, NodeKind::Hidden);
    }
}

fn compute_line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (idx, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# Token-Bucket Rate Limiter

Overview paragraph.

## Configuration

| Field | Default |
| --- | --- |
| `burst` | `40` |

## Checklist

- [x] Ship config
- [ ] Add benchmarks

```bash
# Not a heading!
echo hello
```
";

    #[test]
    fn parses_flat_arena_with_parent_child_hierarchy_and_spans() {
        let doc = Document::parse(SAMPLE);
        assert_eq!(doc.title().as_deref(), Some("Token-Bucket Rate Limiter"));

        // Heading inside fenced code block must not appear in headings().
        let headings = doc.headings();
        let titles: Vec<&str> = headings.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(
            titles,
            ["Token-Bucket Rate Limiter", "Configuration", "Checklist"]
        );

        // Checklist list contains two ListItem children with task checkbox states.
        let list_id = doc
            .top_level()
            .iter()
            .copied()
            .find(|&id| matches!(doc.node(id).map(|n| &n.kind), Some(NodeKind::List { .. })))
            .expect("a checklist");
        let list_node = doc.node(list_id).expect("list node");
        assert_eq!(list_node.parent, Some(doc.root()));
        assert_eq!(list_node.children.len(), 2);

        let first_item = doc
            .node(*list_node.children.first().expect("first child"))
            .expect("first item");
        let second_item = doc
            .node(*list_node.children.get(1).expect("second child"))
            .expect("second item");
        assert!(matches!(
            &first_item.kind,
            NodeKind::ListItem {
                task: Some(TaskState { checked: true, .. })
            }
        ));
        assert!(matches!(
            &second_item.kind,
            NodeKind::ListItem {
                task: Some(TaskState { checked: false, .. })
            }
        ));

        // Toggling the second task flips `[ ]` to `[x]` at the exact byte span.
        let toggled = doc
            .toggle_task(second_item.id)
            .expect("toggled markdown source");
        assert!(toggled.contains("- [x] Add benchmarks"));
        assert!(toggled.contains("- [x] Ship config"));
    }

    #[test]
    fn heading_path_and_line_ranges_track_document_structure() {
        let doc = Document::parse(SAMPLE);
        let table_id = doc
            .top_level()
            .iter()
            .copied()
            .find(|&id| matches!(doc.node(id).map(|n| &n.kind), Some(NodeKind::Table(_))))
            .expect("table node");
        let table = doc.node(table_id).expect("table");
        assert_eq!(
            doc.heading_path_for_offset(table.span.start),
            ["Token-Bucket Rate Limiter", "Configuration"]
        );
        assert_eq!(doc.line_range(&table.span), Some((7, 9)));
    }

    #[test]
    fn hidden_link_definitions_and_frontmatter_are_preserved() {
        let src = "---\ntitle: Spec\n---\n\nBody.\n\n[secret]: https://example.com \"hidden\"\n";
        let doc = Document::parse(src);
        let kinds: Vec<&NodeKind> = doc
            .top_level()
            .iter()
            .filter_map(|&id| doc.node(id).map(|n| &n.kind))
            .collect();
        assert!(matches!(
            kinds.first(),
            Some(NodeKind::Frontmatter {
                kind: FrontmatterKind::Yaml
            })
        ));
        assert!(kinds.iter().any(|kind| matches!(kind, NodeKind::Hidden)));
    }
}
