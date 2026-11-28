//! The coloured marks that tell senders and accounts apart at a glance:
//! initials on a colour that is always the same for the same address.

use gpui_kit::{Div, FontWeight, ParentElement as _, Styled as _, div, px, rgb};

/// Background and text colour of a mark. The pairs are picked to read well
/// on their own, whatever the theme around them.
const PALETTE: [(u32, u32); 6] = [
    (0xDCE8FF, 0x1E3A8A),
    (0xD9F2E6, 0x14532D),
    (0xFBE3D2, 0x7C2D12),
    (0xEADCF8, 0x581C87),
    (0xFDE9B8, 0x713F12),
    (0xD5EEF2, 0x164E63),
];

/// The colours for an address: the same ones every time, in every run.
pub fn colours(address: &str) -> (u32, u32) {
    // FNV-1a; the standard library's hasher is not promised to stay the same.
    let mut hash: u32 = 0x811C_9DC5;
    for byte in address.trim().to_lowercase().bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    PALETTE[hash as usize % PALETTE.len()]
}

/// One or two letters for a sender: the first letters of the first two words
/// of the name, or failing a name the first letter of the address.
pub fn initials(name: Option<&str>, address: Option<&str>) -> String {
    let letters: String = name
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|word| word.chars().find(|character| character.is_alphanumeric()))
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    if !letters.is_empty() {
        return letters;
    }
    address
        .unwrap_or_default()
        .chars()
        .find(|character| character.is_alphanumeric())
        .map_or_else(|| "?".to_owned(), |first| first.to_uppercase().collect())
}

/// A round mark for a sender, `size` pixels across.
pub fn sender(name: Option<&str>, address: Option<&str>, size: f32) -> Div {
    let (background, text) = colours(address.or(name).unwrap_or_default());
    mark(initials(name, address), background, text, size)
        .rounded_full()
        .text_size(px((size * 0.375).round()))
        .font_weight(FontWeight::SEMIBOLD)
}

/// A small rounded square for an account: the first letter of its label, in
/// the colours of its address.
pub fn account(label: &str, address: &str, size: f32) -> Div {
    let (background, text) = colours(address);
    let letter = initials(Some(label), Some(address))
        .chars()
        .take(1)
        .collect();
    mark(letter, background, text, size)
        .rounded(px(5.))
        .text_size(px(11.))
        .font_weight(FontWeight::BOLD)
}

fn mark(letters: String, background: u32, text: u32, size: f32) -> Div {
    div()
        .flex_none()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(background))
        .text_color(rgb(text))
        .line_height(px(size))
        .child(letters)
}

#[cfg(test)]
mod tests {
    use super::{PALETTE, colours, initials};

    #[test]
    fn initials_come_from_the_name_or_failing_that_the_address() {
        let of = |name, address| initials(name, address);
        assert_eq!(of(Some("Knjigovodstvo Lipa d.o.o."), None), "KL");
        assert_eq!(of(Some("đuro šimić"), Some("x@example.com")), "ĐŠ");
        assert_eq!(of(Some("Ana"), None), "A");
        // Quotes and dashes around a name are not letters.
        assert_eq!(of(Some("\"Ana\" - Ured"), None), "AU");
        assert_eq!(of(Some("  "), Some("ured@example.com")), "U");
        assert_eq!(of(None, Some("<ured@example.com>")), "U");
        assert_eq!(of(None, None), "?");
    }

    #[test]
    fn an_address_always_gets_the_same_colours_whatever_its_case() {
        let colour = colours("Ured@Example.com");
        assert_eq!(colour, colours(" ured@example.com "));
        assert!(PALETTE.contains(&colour));
        // Different addresses are spread over the palette.
        let used: std::collections::BTreeSet<_> = (0..40)
            .map(|number| colours(&format!("osoba{number}@example.com")))
            .collect();
        assert_eq!(used.len(), PALETTE.len());
    }
}
