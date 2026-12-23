//! gpclient 3.8 uses an inquire Select prompt after successful portal login.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gateway {
    pub label: String,
    pub address: String,
}

impl Gateway {
    pub fn parse(label: &str) -> Option<Self> {
        let label = label.trim();
        let (_, address) = label.strip_suffix(')')?.rsplit_once(" (")?;
        if address.is_empty() || address.chars().any(char::is_whitespace) {
            return None;
        }
        Some(Self {
            label: label.into(),
            address: address.into(),
        })
    }
}

pub struct Menu {
    pub entries: Vec<Gateway>,
    pub cursor: usize,
    pub previous: bool,
    pub next: bool,
}

impl Menu {
    pub fn parse(output: &str, paging: bool) -> Option<Self> {
        const QUESTION: &str = "Which gateway do you want to connect to?";
        let body = match output.rsplit_once(QUESTION) {
            Some((_, body)) => body,
            // inquire redraws only the changed lines when switching pages.
            None if paging => output,
            _ => return None,
        };
        let mut entries = vec![];
        let mut cursor = None;
        let mut previous = false;
        let mut next = false;
        let mut complete = false;
        for line in body.lines() {
            if line.contains("to move, enter to select") {
                complete = true;
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            let (marker, label) = line.split_once(' ')?;
            match marker {
                ">" if cursor.is_none() => cursor = Some(entries.len()),
                "^" => previous = true,
                "v" => next = true,
                "" => {}
                _ => return None,
            }
            entries.push(Gateway::parse(label)?);
        }
        if !complete && !paging {
            return None;
        }
        Some(Self {
            entries,
            cursor: cursor?,
            previous,
            next,
        })
    }
    // gpclient explicitly enables vim mode. Move relative to the highlighted row.
    pub fn selection(&self, index: usize) -> Option<String> {
        self.entries.get(index)?;
        let key = if index < self.cursor { "k" } else { "j" };
        Some(format!("{}\r", key.repeat(index.abs_diff(self.cursor))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_complete_prompt() {
        let prompt = "? Which gateway do you want to connect to? \n> East (east.example)\n  West (west.example)\nv South (south.example)\n";
        assert!(Menu::parse(prompt, false).is_none());
        let m = Menu::parse(
            &format!("{prompt}↑↓ to move, enter to select, type to filter"),
            false,
        )
        .unwrap();
        assert_eq!(m.entries[1].address, "west.example");
        assert!(m.next);
        assert_eq!(m.selection(2).as_deref(), Some("jj\r"));
        assert!(m.selection(3).is_none());
    }
    #[test]
    fn page_redraw() {
        let m = Menu::parse("\n^ West (west.example)\n> South (south.example)\n", true).unwrap();
        assert!(m.previous);
        assert_eq!(m.selection(0).as_deref(), Some("k\r"));
    }
}
