//! Incremental parsing of a document that arrives in chunks.

use crate::fixup;
use crate::model::{Block, BlockId, DocBlock, Update};
use crate::parse::{self, parse_tracked};
use crate::plain::blocks_to_plain;

/// A Markdown document fed token by token.
///
/// Blocks before the last top-level block are frozen: once a later block has
/// started they can no longer change (CommonMark closes them for good), so a
/// push only re-parses the source from the line where the last block starts.
/// That keeps a push at O(last block + chunk) however long the answer gets.
#[derive(Debug, Default)]
pub struct StreamingDocument {
    source: String,
    blocks: Vec<DocBlock>,
    /// Number of leading `blocks` that are frozen.
    frozen: usize,
    /// Byte offset in `source` of the line where the first unfrozen block starts.
    anchor: usize,
    next_id: u64,
    finished: bool,
    parsed_bytes: u64,
}

impl StreamingDocument {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends `chunk` and re-parses the unfrozen tail. Ignored after [`finish`](Self::finish).
    pub fn push(&mut self, chunk: &str) -> Update {
        if self.finished || chunk.is_empty() {
            return Update::default();
        }
        self.source.push_str(chunk);

        let tail = &self.source[self.anchor..];
        let text = &tail[..fixup::held_back_cut(tail)];
        let unfixed = parse_tracked(text);
        let edits = fixup::compute(text, &unfixed);
        let mut parsed = text.len();
        let (shown, freeze) = if edits.is_empty() {
            let freeze = unfixed.blocks.len().saturating_sub(1);
            (unfixed.blocks, freeze)
        } else {
            let fixed = fixup::apply(text, edits);
            parsed += fixed.len();
            let shown = parse::parse(&fixed);
            // Only what the fixups provably did not touch may be frozen.
            let freeze = shown
                .iter()
                .zip(&unfixed.blocks)
                .take(unfixed.blocks.len().saturating_sub(1))
                .take_while(|(a, b)| a == b)
                .count();
            (shown, freeze)
        };
        let new_anchor = (freeze > 0).then(|| {
            let start = unfixed.starts[freeze];
            self.anchor + text[..start].rfind('\n').map_or(0, |i| i + 1)
        });
        self.parsed_bytes += parsed as u64;

        let update = self.reconcile(self.frozen, shown);
        if let Some(a) = new_anchor {
            self.anchor = a;
            self.frozen += freeze;
        }
        update
    }

    /// Re-parses the whole source without fixups, so constructs that need the
    /// full document (link reference definitions, ...) come out right. Blocks
    /// are matched by position: unchanged ones keep id and revision.
    pub fn finish(&mut self) -> Update {
        if self.finished {
            return Update::default();
        }
        self.finished = true;
        let all = parse::parse(&self.source);
        self.parsed_bytes += self.source.len() as u64;
        let update = self.reconcile(0, all);
        self.frozen = self.blocks.len();
        self.anchor = self.source.len();
        update
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn blocks(&self) -> &[DocBlock] {
        &self.blocks
    }

    /// Everything pushed so far, unmodified.
    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn to_plain_text(&self) -> String {
        blocks_to_plain(self.blocks.iter().map(|b| &b.block))
    }

    /// Total bytes handed to the parser so far; lets tests check that pushes
    /// stay proportional to the tail instead of the whole document.
    #[doc(hidden)]
    pub fn parsed_bytes(&self) -> u64 {
        self.parsed_bytes
    }

    /// Replaces `blocks[from..]` with `new`, matching by position.
    fn reconcile(&mut self, from: usize, new: Vec<Block>) -> Update {
        let mut update = Update::default();
        let new_len = from + new.len();
        for (idx, block) in (from..).zip(new) {
            if let Some(db) = self.blocks.get_mut(idx) {
                if db.block != block {
                    db.block = block;
                    db.revision += 1;
                    update.first_changed.get_or_insert(idx);
                }
            } else {
                let id = BlockId(self.next_id);
                self.next_id += 1;
                self.blocks.push(DocBlock {
                    id,
                    revision: 0,
                    block,
                });
                update.first_changed.get_or_insert(idx);
            }
        }
        if self.blocks.len() > new_len {
            update.removed = self.blocks.drain(new_len..).map(|b| b.id).collect();
        }
        update
    }
}
