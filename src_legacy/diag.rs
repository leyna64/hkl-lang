//! Compiler error messages.

use crate::token::Span;

#[derive(Debug, Clone, PartialEq)]
pub struct Diag {
    pub msg: String,
    pub span: Span,
    /// A warning is reported but does not stop compilation.
    pub is_warning: bool,
}

impl Diag {
    /// An error.
    pub fn new(msg: impl Into<String>, span: Span) -> Diag {
        Diag { msg: msg.into(), span, is_warning: false }
    }

    pub fn warning(msg: impl Into<String>, span: Span) -> Diag {
        Diag { msg: msg.into(), span, is_warning: true }
    }

    /// 1-based line and column of the start of the span.
    pub fn line_col(&self, src: &str) -> (usize, usize) {
        let start = (self.span.start as usize).min(src.len());
        let before = &src[..start];
        let line = before.matches('\n').count() + 1;
        let line_start = before.rfind('\n').map_or(0, |i| i + 1);
        let col = before[line_start..].chars().count() + 1;
        (line, col)
    }

    /// Formats the error with the offending source line and a marker under it.
    pub fn render(&self, file: &str, src: &str) -> String {
        let (line, col) = self.line_col(src);
        let start = (self.span.start as usize).min(src.len());
        let line_start = src[..start].rfind('\n').map_or(0, |i| i + 1);
        let line_end = src[start..].find('\n').map_or(src.len(), |i| start + i);
        let text = src[line_start..line_end].trim_end_matches('\r');

        let end = (self.span.end as usize).clamp(start, line_end);
        let width = src[start..end].chars().count().max(1);
        let gutter = line.to_string();
        let pad = " ".repeat(gutter.len());
        // Keep tabs in the indent so the marker lines up with the source line.
        let indent: String = src[line_start..start]
            .chars()
            .map(|c| if c == '\t' { '\t' } else { ' ' })
            .collect();

        format!(
            "{file}:{line}:{col}: {kind}: {msg}\n {pad} |\n {gutter} | {text}\n {pad} | {indent}{marks}",
            kind = if self.is_warning { "warning" } else { "error" },
            msg = self.msg,
            marks = "^".repeat(width),
        )
    }
}
