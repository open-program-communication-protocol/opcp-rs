//! The key file format of the Desktop Entry Specification, also used by
//! Flatpak's `.flatpak-info`.

/// Groups of `key=value` entries, in order. Values are kept raw; see
/// [`unescape`] and [`list`].
#[derive(Debug, Clone, Default)]
pub struct KeyFile {
    groups: Vec<(String, Vec<(String, String)>)>,
}

impl KeyFile {
    /// Parses the file. Lines before the first group, other than comments
    /// and blank lines, make it invalid; so do lines that are neither a
    /// group header nor an entry.
    pub fn parse(text: &str) -> Option<Self> {
        let mut kf = Self::default();
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            let trimmed = line.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(name) = trimmed.strip_prefix('[') {
                let name = name.trim_end().strip_suffix(']')?;
                if name.contains(['[', ']']) || name.chars().any(char::is_control) {
                    return None;
                }
                kf.groups.push((name.to_owned(), Vec::new()));
                continue;
            }
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            if key.is_empty() {
                return None;
            }
            let (_, entries) = kf.groups.last_mut()?;
            entries.push((key.to_owned(), value.trim_start().to_owned()));
        }
        Some(kf)
    }

    pub fn first_group(&self) -> Option<&str> {
        self.groups.first().map(|(n, _)| n.as_str())
    }

    /// The raw value of `key` in the first group named `group`. The first
    /// entry of a key wins.
    pub fn get(&self, group: &str, key: &str) -> Option<&str> {
        self.groups
            .iter()
            .find(|(n, _)| n == group)?
            .1
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// Unescapes a `string` or `localestring` value: `\s`, `\n`, `\t`, `\r`
/// and `\\`.
pub fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Splits a list value on `;`, honouring `\;`, and unescapes each element.
/// A trailing `;` does not add an empty element.
pub fn list(v: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(';') => cur.push(';'),
                Some(o) => {
                    cur.push('\\');
                    cur.push(o);
                }
                None => cur.push('\\'),
            },
            ';' => items.push(unescape(&std::mem::take(&mut cur))),
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        items.push(unescape(&cur));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_groups_and_entries() {
        let kf = KeyFile::parse(
            "# c\n\n[Desktop Entry]\nName = Files\nName[es]=Archivos\nName=dup\n[Other]\nX=1\n",
        )
        .unwrap();
        assert_eq!(kf.first_group(), Some("Desktop Entry"));
        assert_eq!(kf.get("Desktop Entry", "Name"), Some("Files"));
        assert_eq!(kf.get("Desktop Entry", "Name[es]"), Some("Archivos"));
        assert_eq!(kf.get("Other", "X"), Some("1"));
        assert_eq!(kf.get("Other", "Name"), None);
        assert!(KeyFile::parse("Name=x\n").is_none());
        assert!(KeyFile::parse("[A]\nnot an entry\n").is_none());
        assert!(KeyFile::parse("[A\n").is_none());
    }

    #[test]
    fn values() {
        assert_eq!(unescape(r"a\sb\\c\nd"), "a b\\c\nd");
        assert_eq!(list(r"a;b\;c;;d;"), vec!["a", "b;c", "", "d"]);
        assert_eq!(
            list("text/plain;image/png"),
            vec!["text/plain", "image/png"]
        );
    }
}
