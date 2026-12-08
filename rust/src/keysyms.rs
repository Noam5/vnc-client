//! Keysym lookups backed by the generated table.

#[path = "keysyms_table.rs"]
mod table;

/// Keysym for a multi-character key name such as `Return`.
pub fn for_name(name: &str) -> Option<u32> {
    table::BY_NAME
        .binary_search_by(|(n, _)| (*n).cmp(name))
        .ok()
        .map(|i| table::BY_NAME[i].1)
}

/// Keysym for a single character.
pub fn for_char(c: char) -> Option<u32> {
    table::BY_CHAR
        .binary_search_by(|(ch, _)| ch.cmp(&c))
        .ok()
        .map(|i| table::BY_CHAR[i].1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keysym_lookups() {
        assert_eq!(for_char('a'), Some(97));
        assert_eq!(for_char('A'), Some(65));
        assert_eq!(for_char('é'), Some(233));
        assert_eq!(for_char('€'), Some(8364));
        assert_eq!(for_name("Return"), Some(65293));
        assert_eq!(for_char('😀'), None);
    }

    #[test]
    fn table_counts() {
        assert_eq!(table::BY_NAME.len(), 2045);
        assert_eq!(table::BY_CHAR.len(), 1529);
    }
}
