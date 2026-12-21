//! Inline content flattened to text + style ranges, the shape DirectWrite
//! formatting ranges and Slint `StyledText` want.

use std::ops::Range;

use crate::model::Inline;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InlineStyle {
    pub strong: bool,
    pub emphasis: bool,
    pub strike: bool,
    pub code: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyleSpan {
    /// Byte range into [`StyledText::text`].
    pub range: Range<usize>,
    pub style: InlineStyle,
    /// Index into [`StyledText::links`].
    pub link: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyledText {
    pub text: String,
    /// Sorted, non-overlapping, covering all of `text`; neighbours with equal
    /// style and link are merged.
    pub spans: Vec<StyleSpan>,
    /// One entry per link occurrence.
    pub links: Vec<String>,
}

impl StyledText {
    fn push(&mut self, s: &str, style: InlineStyle, link: Option<usize>) {
        if s.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(s);
        let end = self.text.len();
        if let Some(last) = self.spans.last_mut()
            && last.style == style
            && last.link == link
            && last.range.end == start
        {
            last.range.end = end;
            return;
        }
        self.spans.push(StyleSpan {
            range: start..end,
            style,
            link,
        });
    }
}

/// Flattens inline content: soft breaks become " ", hard breaks "\n".
pub fn styled_text(inlines: &[Inline]) -> StyledText {
    let mut out = StyledText::default();
    walk(inlines, InlineStyle::default(), None, &mut out);
    out
}

fn walk(inlines: &[Inline], style: InlineStyle, link: Option<usize>, out: &mut StyledText) {
    for inl in inlines {
        match inl {
            Inline::Text(t) => out.push(t, style, link),
            Inline::Code(t) => out.push(
                t,
                InlineStyle {
                    code: true,
                    ..style
                },
                link,
            ),
            Inline::Strong(c) => walk(
                c,
                InlineStyle {
                    strong: true,
                    ..style
                },
                link,
                out,
            ),
            Inline::Emphasis(c) => walk(
                c,
                InlineStyle {
                    emphasis: true,
                    ..style
                },
                link,
                out,
            ),
            Inline::Strikethrough(c) => walk(
                c,
                InlineStyle {
                    strike: true,
                    ..style
                },
                link,
                out,
            ),
            Inline::Link { url, children } => {
                let idx = out.links.len();
                out.links.push(url.clone());
                if children.is_empty() {
                    out.push(url, style, Some(idx));
                } else {
                    walk(children, style, Some(idx), out);
                }
            }
            Inline::SoftBreak => out.push(" ", style, link),
            Inline::HardBreak => out.push("\n", style, link),
        }
    }
}
