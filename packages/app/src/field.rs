// Copied from bdag (packages/app/src/field.rs); keep in sync until the shared shell is extracted.
//! A small single-line text field with a cursor.

use crate::keymap::Action;

/// What a key press did to a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldOutcome {
    /// The text or cursor changed.
    Changed,
    /// The action is not an editing action.
    Ignored,
}

/// An editable line of text.
#[derive(Clone, Default)]
pub struct TextField {
    text: String,
    cursor: usize,
    /// Render as bullets.
    pub masked: bool,
    /// Placeholder shown when empty.
    pub placeholder: String,
}

impl std::fmt::Debug for TextField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextField")
            .field("len", &self.text.chars().count())
            .field("masked", &self.masked)
            .finish_non_exhaustive()
    }
}

impl TextField {
    /// An empty field with a placeholder.
    #[must_use]
    pub fn new(placeholder: impl Into<String>) -> Self {
        Self {
            placeholder: placeholder.into(),
            ..Self::default()
        }
    }

    /// A masked field (passwords, secrets).
    #[must_use]
    pub fn secret(placeholder: impl Into<String>) -> Self {
        Self {
            masked: true,
            ..Self::new(placeholder)
        }
    }

    /// Start with a value.
    #[must_use]
    pub fn with_value(mut self, value: &str) -> Self {
        self.set(value);
        self
    }

    /// The current text.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.text
    }

    /// Whether the field is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Cursor position in characters.
    #[must_use]
    pub const fn cursor(&self) -> usize {
        self.cursor
    }

    /// Move the cursor to the character at display column `column` (a
    /// click), or to the end past the text.
    pub fn place_cursor(&mut self, column: u16) {
        let mut x = 0u16;
        let mut cursor = 0;
        for c in self.display().chars() {
            let w = crate::ui::width_of(c.encode_utf8(&mut [0; 4]));
            // Past the middle of a character puts the cursor after it.
            if x + w.div_ceil(2) > column {
                break;
            }
            x += w;
            cursor += 1;
        }
        self.cursor = cursor;
    }

    /// The displayed text split at the cursor.
    #[must_use]
    pub fn split_at_cursor(&self) -> (String, String) {
        let shown = self.display();
        let at = shown
            .char_indices()
            .nth(self.cursor)
            .map_or(shown.len(), |(i, _)| i);
        (shown[..at].to_owned(), shown[at..].to_owned())
    }

    /// Move the cursor (clamped to the text).
    pub fn set_cursor(&mut self, cursor: usize) {
        self.cursor = cursor.min(self.text.chars().count());
    }

    /// Replace the text (cursor to end).
    pub fn set(&mut self, value: &str) {
        value.clone_into(&mut self.text);
        self.cursor = value.chars().count();
    }

    /// Clear the text.
    pub fn clear(&mut self) {
        self.set("");
    }

    /// Take the text, clearing the field.
    pub fn take(&mut self) -> String {
        let value = self.text.clone();
        self.clear();
        value
    }

    /// Insert text at the cursor (paste).
    pub fn insert_str(&mut self, s: &str) {
        for c in s.chars().filter(|c| !c.is_control()) {
            self.insert(c);
        }
    }

    fn byte_index(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map_or(self.text.len(), |(i, _)| i)
    }

    fn insert(&mut self, c: char) {
        let at = self.byte_index(self.cursor);
        self.text.insert(at, c);
        self.cursor += 1;
    }

    /// The text as displayed (bullets when masked).
    #[must_use]
    pub fn display(&self) -> String {
        if self.masked {
            "•".repeat(self.text.chars().count())
        } else {
            self.text.clone()
        }
    }

    /// Type a character at the cursor.
    pub fn type_char(&mut self, c: char) {
        self.insert(c);
    }

    /// Apply an editing action ([`Scope::Input`](crate::keymap::Scope::Input)).
    /// Submit and cancel are the caller's; they are [`FieldOutcome::Ignored`].
    pub fn edit(&mut self, action: Action) -> FieldOutcome {
        let len = self.text.chars().count();
        match action {
            Action::InputStart => self.cursor = 0,
            Action::InputEnd => self.cursor = len,
            Action::InputDeleteToStart => {
                let at = self.byte_index(self.cursor);
                self.text.replace_range(..at, "");
                self.cursor = 0;
            }
            Action::InputDeleteToEnd => {
                let at = self.byte_index(self.cursor);
                self.text.truncate(at);
            }
            Action::InputDeleteWord => {
                let chars: Vec<char> = self.text.chars().collect();
                let mut start = self.cursor;
                while start > 0 && chars[start - 1].is_whitespace() {
                    start -= 1;
                }
                while start > 0 && !chars[start - 1].is_whitespace() {
                    start -= 1;
                }
                let (a, b) = (self.byte_index(start), self.byte_index(self.cursor));
                self.text.replace_range(a..b, "");
                self.cursor = start;
            }
            Action::InputBackspace => {
                if self.cursor > 0 {
                    let (a, b) = (
                        self.byte_index(self.cursor - 1),
                        self.byte_index(self.cursor),
                    );
                    self.text.replace_range(a..b, "");
                    self.cursor -= 1;
                }
            }
            Action::InputDelete => {
                if self.cursor < len {
                    let (a, b) = (
                        self.byte_index(self.cursor),
                        self.byte_index(self.cursor + 1),
                    );
                    self.text.replace_range(a..b, "");
                }
            }
            Action::InputLeft => self.cursor = self.cursor.saturating_sub(1),
            Action::InputRight => self.cursor = (self.cursor + 1).min(len),
            _ => return FieldOutcome::Ignored,
        }
        FieldOutcome::Changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing() {
        let mut f = TextField::new("x");
        for c in "helo".chars() {
            f.type_char(c);
        }
        f.edit(Action::InputLeft);
        f.type_char('l');
        assert_eq!(f.value(), "hello");
        f.edit(Action::InputStart);
        f.edit(Action::InputDelete);
        assert_eq!(f.value(), "ello");
        f.edit(Action::InputEnd);
        f.edit(Action::InputBackspace);
        assert_eq!(f.value(), "ell");
        f.type_char(' ');
        f.type_char('x');
        f.edit(Action::InputDeleteWord);
        assert_eq!(f.value(), "ell ");
        assert_eq!(f.edit(Action::InputSubmit), FieldOutcome::Ignored);
        assert_eq!(f.take(), "ell ");
        assert!(f.is_empty());
    }

    #[test]
    fn masked_display_and_unicode() {
        let mut f = TextField::secret("secret");
        f.insert_str("pä55");
        assert_eq!(f.display(), "••••");
        f.edit(Action::InputBackspace);
        assert_eq!(f.value(), "pä5");
    }
}
