//! Some relays put reasoning inline in the answer as `<think>...</think>`.

const OPEN: &str = "<think>";
const CLOSE: &str = "</think>";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TaggedPart {
    Text(String),
    Reasoning(String),
    ThinkingCompleted,
}

#[derive(Debug, Default)]
pub(crate) struct ThinkTagParser {
    /// The start of a tag that may finish in the next delta.
    carry: String,
    inside: bool,
}

impl ThinkTagParser {
    fn content(&self, text: &str) -> TaggedPart {
        if self.inside {
            TaggedPart::Reasoning(text.to_string())
        } else {
            TaggedPart::Text(text.to_string())
        }
    }

    pub(crate) fn consume(&mut self, text: &str) -> Vec<TaggedPart> {
        let mut parts = Vec::new();
        if text.is_empty() {
            return parts;
        }
        let input = std::mem::take(&mut self.carry) + text;
        let mut rest = input.as_str();
        while !rest.is_empty() {
            let tag = if self.inside { CLOSE } else { OPEN };
            let Some(at) = rest.find(tag) else {
                // The tags are ASCII, so a matching suffix starts on a boundary.
                let held = (1..tag.len())
                    .rev()
                    .find(|&size| rest.ends_with(&tag[..size]))
                    .unwrap_or(0);
                let (now, later) = rest.split_at(rest.len() - held);
                if !now.is_empty() {
                    parts.push(self.content(now));
                }
                self.carry = later.to_string();
                break;
            };
            if at > 0 {
                parts.push(self.content(&rest[..at]));
            }
            if self.inside {
                parts.push(TaggedPart::ThinkingCompleted);
            }
            self.inside = !self.inside;
            rest = &rest[at + tag.len()..];
        }
        parts
    }

    /// Releases a held partial tag as ordinary content.
    pub(crate) fn flush(&mut self) -> Option<TaggedPart> {
        let carry = std::mem::take(&mut self.carry);
        (!carry.is_empty()).then(|| self.content(&carry))
    }
}
