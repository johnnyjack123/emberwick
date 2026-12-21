//! The renderer-agnostic block model.

/// A top-level or nested block of a Markdown document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// ATX or setext heading; `level` is 1..=6.
    Heading {
        level: u8,
        content: Vec<Inline>,
    },
    Paragraph(Vec<Inline>),
    List(List),
    CodeBlock(CodeBlock),
    Quote(Vec<Block>),
    Rule,
    Table(Table),
}

/// A bullet or ordered list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
    /// `Some(n)` for an ordered list whose first number is `n`, `None` for bullets.
    pub start: Option<u64>,
    /// Tight lists get no paragraph spacing between items. Their inline content
    /// is still wrapped in [`Block::Paragraph`], so renderers only need this for spacing.
    pub tight: bool,
    pub items: Vec<ListItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    /// `Some(checked)` for task items (`- [ ]` / `- [x]`).
    pub task: Option<bool>,
    /// Item content; nested lists live here as [`Block::List`].
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeBlock {
    /// First word of the fence info string, `None` if empty or indented.
    pub lang: Option<String>,
    /// Code without the trailing newline of the last line.
    pub text: String,
    /// `false` only for a fenced block whose closing fence has not arrived (yet).
    pub closed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alignment {
    None,
    Left,
    Center,
    Right,
}

/// A table; a cell is a `Vec<Inline>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub alignments: Vec<Alignment>,
    pub header: Vec<Vec<Inline>>,
    pub rows: Vec<Vec<Vec<Inline>>>,
}

/// Inline content. Adjacent `Text` nodes are always merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inline {
    Text(String),
    Strong(Vec<Inline>),
    Emphasis(Vec<Inline>),
    Strikethrough(Vec<Inline>),
    Code(String),
    /// Also used for images (children = alt text), autolinks and bare URLs.
    Link {
        url: String,
        children: Vec<Inline>,
    },
    SoftBreak,
    HardBreak,
}

/// Stable identity of a block in a [`crate::StreamingDocument`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub u64);

/// A block with identity, as kept by [`crate::StreamingDocument`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocBlock {
    pub id: BlockId,
    /// Starts at 0 and increments whenever `block` changes.
    pub revision: u32,
    pub block: Block,
}

/// What a `push`/`finish` changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Update {
    /// Index into `blocks()` of the first added or changed block; blocks
    /// before it are untouched. `None` if nothing was added or changed.
    pub first_changed: Option<usize>,
    /// Blocks that no longer exist.
    pub removed: Vec<BlockId>,
}

impl Update {
    /// `true` if nothing changed.
    pub fn is_empty(&self) -> bool {
        self.first_changed.is_none() && self.removed.is_empty()
    }
}
