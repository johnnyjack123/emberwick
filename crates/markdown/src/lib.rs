//! Renderer-agnostic Markdown block model, built for streamed LLM answers.
//!
//! [`parse`] turns a complete document into [`Block`]s. [`StreamingDocument`]
//! does the same for text that arrives token by token: each push re-parses
//! only the last top-level block and patches unfinished markup (open `**`,
//! half-typed links, table headers without delimiter row, ...) so the partial
//! answer already renders the way it will look when complete.

mod fixup;
mod model;
mod parse;
mod plain;
mod stream;
mod styled;

pub use model::{
    Alignment, Block, BlockId, CodeBlock, DocBlock, Inline, List, ListItem, Table, Update,
};
pub use parse::parse;
pub use plain::{inlines_to_plain_text, to_plain_text};
pub use stream::StreamingDocument;
pub use styled::{InlineStyle, StyleSpan, StyledText, styled_text};
