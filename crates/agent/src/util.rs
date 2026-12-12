/// Make a peer-provided display name safe to show: no control characters,
/// at most 64 characters, never empty.
pub fn clean_name(name: &str) -> String {
    let s: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let s = s.trim().to_string();
    if s.is_empty() {
        "Unnamed device".to_string()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_are_cleaned() {
        assert_eq!(super::clean_name("  a\u{1b}[31mb\n "), "a[31mb");
        assert_eq!(super::clean_name(""), "Unnamed device");
        assert_eq!(super::clean_name(&"x".repeat(100)).len(), 64);
    }
}
