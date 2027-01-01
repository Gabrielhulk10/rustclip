//! The part of the `.po` format that the files of this folder use.

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// Tells apart two meanings of the same Italian words. Only the window uses it.
    pub context: String,
    pub id: String,
    pub text: String,
}

/// Every entry but the header, which has no id.
pub fn read(po: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut entry = Entry::default();
    let mut field = 0;
    for (number, line) in po.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (word, quoted) = line.split_at(line.find('"').unwrap_or_else(|| panic!("line {}: no text", number + 1)));
        let new = match word.trim() {
            "msgctxt" => 1,
            "msgid" => 2,
            "msgstr" => 3,
            "" => field,
            other => panic!("line {}: {other} is not read here", number + 1),
        };
        // After a translation, another entry starts.
        if field == 3 && new < 3 {
            entries.push(std::mem::take(&mut entry));
        }
        field = new;
        let to = [&mut entry.context, &mut entry.id, &mut entry.text];
        let [context, id, text] = to;
        let part = unquote(quoted);
        match field {
            1 => context.push_str(&part),
            2 => id.push_str(&part),
            _ => text.push_str(&part),
        }
    }
    entries.push(entry);
    entries.retain(|e| !e.id.is_empty());
    entries
}

/// What a text in quotes says, as Rust, Slint and `.po` files write it. A `\` at the end of a line skips to the next word.
pub fn unquote(quoted: &str) -> String {
    let inside = quoted.trim().trim_start_matches('"');
    let inside = inside.strip_suffix('"').unwrap_or(inside);
    let mut text = String::new();
    let mut chars = inside.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n') => text.push('\n'),
                Some('\n') => while chars.next_if(|c| c.is_whitespace()).is_some() {},
                Some(other) => text.push(other),
                None => {}
            },
            c => text.push(c),
        }
    }
    text
}
