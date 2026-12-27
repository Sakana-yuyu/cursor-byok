//! DeepSeek's chat template tokens (`<｜...｜>`) sometimes leak into output.

const OPEN: &str = "<｜";
const CLOSE: &str = "｜>";
/// Longer than this and it is ordinary text.
const MAX_TOKEN_BYTES: usize = 128;

#[derive(Debug, Default)]
pub(crate) struct SpecialTokenStripper {
    held: String,
    active: bool,
}

impl SpecialTokenStripper {
    /// `deepseek` starts stripping at once, so a token split across the first
    /// deltas is still caught; otherwise it starts when `<｜` is first seen.
    pub(crate) fn new(deepseek: bool) -> Self {
        Self {
            held: String::new(),
            active: deepseek,
        }
    }

    pub(crate) fn feed(&mut self, text: &str) -> String {
        if text.is_empty() || (!self.active && !text.contains(OPEN)) {
            return text.to_string();
        }
        self.active = true;
        self.held.push_str(text);
        let mut output = String::new();
        loop {
            let Some(start) = self.held.find('<') else {
                output.push_str(&std::mem::take(&mut self.held));
                return output;
            };
            output.push_str(&self.held[..start]);
            self.held.drain(..start);
            if !self.held.starts_with(OPEN) && !OPEN.starts_with(self.held.as_str()) {
                output.push_str(&std::mem::take(&mut self.held));
                return output;
            }
            match self.held.find(CLOSE) {
                Some(end) => {
                    self.held.drain(..end + CLOSE.len());
                }
                None => {
                    if self.held.len() >= MAX_TOKEN_BYTES {
                        output.push_str(&std::mem::take(&mut self.held));
                    }
                    return output;
                }
            }
        }
    }

    pub(crate) fn flush(&mut self) -> String {
        std::mem::take(&mut self.held)
    }
}
