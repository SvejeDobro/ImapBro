//! Modified UTF-7, the encoding of non-ASCII mailbox names (RFC 3501, 5.1.3).
//!
//! Printable ASCII stands for itself, except `&`, which is written `&-`.
//! Everything else is UTF-16BE in base64 (with `,` instead of `/` and without
//! padding) between `&` and `-`: `Poslano/Ra&AQ0-uni` is `Poslano/Računi`.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";

/// Decodes a mailbox name as sent by the server.
///
/// Returns `None` if the name is not valid modified UTF-7; the caller should
/// then show the name as it came. Characters outside ASCII pass through, since
/// some servers send UTF-8 names without announcing it.
pub fn decode(name: &str) -> Option<String> {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after.find('-')?;
        let shifted = &after[..end];
        if shifted.is_empty() {
            out.push('&');
        } else {
            let bytes = decode_base64(shifted)?;
            let (pairs, odd) = bytes.as_chunks::<2>();
            if !odd.is_empty() {
                return None;
            }
            let units = pairs.iter().map(|pair| u16::from_be_bytes(*pair));
            for decoded in char::decode_utf16(units) {
                out.push(decoded.ok()?);
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// Encodes a mailbox name for sending to the server.
pub fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut shifted: Vec<u8> = Vec::new();
    for character in name.chars() {
        if (' '..='~').contains(&character) {
            flush_shifted(&mut out, &mut shifted);
            if character == '&' {
                out.push_str("&-");
            } else {
                out.push(character);
            }
        } else {
            let mut units = [0u16; 2];
            for unit in character.encode_utf16(&mut units) {
                shifted.extend_from_slice(&unit.to_be_bytes());
            }
        }
    }
    flush_shifted(&mut out, &mut shifted);
    out
}

fn flush_shifted(out: &mut String, shifted: &mut Vec<u8>) {
    if shifted.is_empty() {
        return;
    }
    out.push('&');
    for chunk in shifted.chunks(3) {
        let mut group = [0u8; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        // 1 byte needs 2 digits, 2 bytes need 3, 3 bytes need 4.
        for digit in 0..=chunk.len() {
            let index = (bits >> (18 - 6 * digit)) & 0x3F;
            out.push(ALPHABET[index as usize] as char);
        }
    }
    out.push('-');
    shifted.clear();
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut bits: u32 = 0;
    let mut bit_count = 0;
    for byte in text.bytes() {
        let value = ALPHABET.iter().position(|&digit| digit == byte)?;
        bits = (bits << 6) | value as u32;
        bit_count += 6;
        if bit_count >= 8 {
            bit_count -= 8;
            out.push((bits >> bit_count) as u8);
            bits &= (1 << bit_count) - 1;
        }
    }
    // Whatever is left is padding and must be zero.
    (bits == 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_names_are_unchanged() {
        assert_eq!(
            decode("INBOX/Sent Items").as_deref(),
            Some("INBOX/Sent Items")
        );
        assert_eq!(encode("INBOX/Sent Items"), "INBOX/Sent Items");
    }

    #[test]
    fn the_rfc_3501_example_decodes_and_encodes() {
        let encoded = "~peter/mail/&U,BTFw-/&ZeVnLIqe-";
        let decoded = "~peter/mail/台北/日本語";
        assert_eq!(decode(encoded).as_deref(), Some(decoded));
        assert_eq!(encode(decoded), encoded);
    }

    #[test]
    fn croatian_letters_round_trip() {
        assert_eq!(decode("&AWA-alabahter").as_deref(), Some("Šalabahter"));
        assert_eq!(encode("Šalabahter"), "&AWA-alabahter");
        for name in ["Računi/Plaćeno", "Čćžšđ ČĆŽŠĐ", "Poslano", "Smeće 🗑 2024"] {
            assert_eq!(decode(&encode(name)).as_deref(), Some(name), "{name}");
        }
    }

    #[test]
    fn ampersand_is_escaped() {
        assert_eq!(encode("Ponude & ugovori"), "Ponude &- ugovori");
        assert_eq!(
            decode("Ponude &- ugovori").as_deref(),
            Some("Ponude & ugovori")
        );
    }

    #[test]
    fn encoded_names_are_plain_ascii() {
        assert!(encode("Računi/Plaćeno 🗑").is_ascii());
    }

    #[test]
    fn invalid_input_is_rejected() {
        // Shift sequence that never ends.
        assert_eq!(decode("Ra&AQ0"), None);
        // Not base64.
        assert_eq!(decode("&!!!-"), None);
        // Half a UTF-16 unit.
        assert_eq!(decode("&AQ-"), None);
        // A lone surrogate.
        assert_eq!(decode("&2D0-"), None);
        // Non-zero padding bits.
        assert_eq!(decode("&AWB-"), None);
    }

    #[test]
    fn utf8_names_from_lenient_servers_pass_through() {
        assert_eq!(decode("Računi").as_deref(), Some("Računi"));
    }
}
