//! EAN-13 barcodes drawn with block characters, black on a forced white background, so a till's
//! scanner can read them off the screen (the same format as the AH Bonuskaart).

/// The left-hand "L" codes; "R" codes are their complement and "G" codes the reversed R codes.
const L: [&str; 10] =
    ["0001101", "0011001", "0010011", "0111101", "0100011", "0110001", "0101111", "0111011", "0110111", "0001011"];

/// L/G choice for the left six digits, by the first digit (which is not drawn itself).
const PARITY: [&str; 10] =
    ["LLLLLL", "LLGLGG", "LLGGLG", "LLGGGL", "LGLLGG", "LGGLLG", "LGGGLL", "LGLGLG", "LGLGGL", "LGGLGL"];

/// Empty modules each side; EAN-13 asks for at least 11 left and 7 right.
const QUIET: usize = 11;

/// The check digit for 12 digits.
pub fn check_digit(digits: &[u8]) -> u8 {
    let sum: u32 = digits.iter().take(12).enumerate().map(|(i, d)| if i % 2 == 0 { *d as u32 } else { *d as u32 * 3 }).sum();
    ((10 - sum % 10) % 10) as u8
}

/// The 13 digits of a valid EAN-13 (spaces allowed), or why it isn't one.
pub fn parse_ean13(text: &str) -> Result<Vec<u8>, String> {
    let digits: Vec<u8> = text.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_digit(10).map(|d| d as u8)).collect::<Option<_>>().ok_or("only digits, please.")?;
    if digits.len() != 13 {
        return Err(format!("a card number has 13 digits, this has {}.", digits.len()));
    }
    if check_digit(&digits) != digits[12] {
        return Err("the last digit doesn't match (check digit); is there a typo?".into());
    }
    Ok(digits)
}

fn code(digit: u8, set: char) -> String {
    let l = L[digit as usize];
    match set {
        'L' => l.to_string(),
        'R' => l.chars().map(|b| if b == '0' { '1' } else { '0' }).collect(),
        _ => l.chars().map(|b| if b == '0' { '1' } else { '0' }).rev().collect(), // G
    }
}

/// The 95 modules (true = bar) of an EAN-13.
pub fn modules(digits: &[u8]) -> Vec<bool> {
    let parity: Vec<char> = PARITY[digits[0] as usize].chars().collect();
    let mut bits = String::from("101");
    for (i, d) in digits[1..7].iter().enumerate() {
        bits += &code(*d, parity[i]);
    }
    bits += "01010";
    for d in &digits[7..13] {
        bits += &code(*d, 'R');
    }
    bits += "101";
    bits.chars().map(|b| b == '1').collect()
}

/// Rows of block characters: `bar_rows` of bars and a row with the digits, with a white margin all
/// round. Uses 2, 1 or ½ character per module, whichever is the widest that fits `max_width`.
/// None when even the narrowest doesn't fit.
pub fn render(digits: &[u8], max_width: usize, bar_rows: usize, color: bool) -> Option<Vec<String>> {
    let mut m = vec![false; QUIET];
    m.extend(modules(digits));
    m.extend(vec![false; QUIET]);
    let cells: Vec<char> = if m.len() * 2 <= max_width {
        m.iter().flat_map(|b| [*b, *b]).map(|b| if b { '█' } else { ' ' }).collect()
    } else if m.len() <= max_width {
        m.iter().map(|b| if *b { '█' } else { ' ' }).collect()
    } else if m.len().div_ceil(2) <= max_width {
        m.chunks(2)
            .map(|p| match (p[0], p.get(1).copied().unwrap_or(false)) {
                (true, true) => '█',
                (true, false) => '▌',
                (false, true) => '▐',
                (false, false) => ' ',
            })
            .collect()
    } else {
        return None;
    };
    let w = cells.len();
    let bars: String = cells.iter().collect();
    let text: String = digits.iter().map(|d| char::from(b'0' + d)).collect();
    let text = format!("{:^w$}", format!("{} {} {}", &text[..1], &text[1..7], &text[7..]));
    let blank = " ".repeat(w);
    let mut rows = vec![blank.clone()];
    rows.extend(std::iter::repeat_n(bars, bar_rows));
    rows.push(text);
    rows.push(blank);
    // black on white whatever the terminal's theme: scanners need dark bars on a light background
    Some(if color { rows.into_iter().map(|r| format!("\x1b[38;5;16;48;5;231m{r}\x1b[0m")).collect() } else { rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_tables_follow_the_standard() {
        for (d, l) in L.iter().enumerate() {
            let d = d as u8;
            assert_eq!(l.len(), 7);
            assert!(l.starts_with('0') && l.ends_with('1'), "L codes start with a space and end with a bar");
            assert_eq!(l.matches('1').count() % 2, 1, "L codes have odd parity");
            assert_eq!(l.split('0').filter(|s| !s.is_empty()).count(), 2, "two bars per digit");
            let r = code(d, 'R');
            assert!(r.starts_with('1') && r.ends_with('0'));
            assert_eq!(code(d, 'G'), r.chars().rev().collect::<String>());
            assert_eq!(code(d, 'G').matches('1').count() % 2, 0, "G codes have even parity");
        }
        // all 20 left-hand codes differ, so every digit can be read back
        let mut all: Vec<String> = (0..10).flat_map(|d| [code(d, 'L'), code(d, 'G')]).collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 20);
        assert!(PARITY.iter().all(|p| p.starts_with('L') && p.len() == 6));
    }

    #[test]
    fn computes_check_digits() {
        assert_eq!(check_digit(&[4, 0, 0, 6, 3, 8, 1, 3, 3, 3, 9, 3]), 1); // 4006381333931
        assert_eq!(check_digit(&[0; 12]), 0);
    }

    #[test]
    fn parses_card_numbers() {
        assert_eq!(parse_ean13("4006381333931").unwrap()[0], 4);
        assert!(parse_ean13("4006 3813 3393 1").is_ok());
        assert!(parse_ean13("4006381333932").is_err());
        assert!(parse_ean13("400638133393").is_err());
        assert!(parse_ean13("40063813339a1").is_err());
    }

    /// Read modules back into digits, the way a scanner does.
    fn decode(m: &[bool]) -> Vec<u8> {
        let bits: String = m.iter().map(|b| if *b { '1' } else { '0' }).collect();
        assert_eq!(&bits[..3], "101");
        assert_eq!(&bits[45..50], "01010");
        assert_eq!(&bits[92..], "101");
        let find = |chunk: &str, sets: &[char]| -> (u8, char) {
            (0..10u8).flat_map(|d| sets.iter().map(move |s| (d, *s))).find(|(d, s)| code(*d, *s) == chunk).expect("valid code")
        };
        let left: Vec<(u8, char)> = (0..6).map(|i| find(&bits[3 + i * 7..10 + i * 7], &['L', 'G'])).collect();
        let parity: String = left.iter().map(|(_, s)| *s).collect();
        let first = PARITY.iter().position(|p| *p == parity).expect("known parity") as u8;
        let right = (0..6).map(|i| find(&bits[50 + i * 7..57 + i * 7], &['R']).0);
        std::iter::once(first).chain(left.iter().map(|(d, _)| *d)).chain(right).collect()
    }

    #[test]
    fn encodes_and_decodes() {
        // one prefix for every first digit, so every parity pattern is used
        for prefix in ["400638133393", "871132751430", "262000000000", "000000000000", "978020137962", "123456789012", "598765432109", "312121212121", "699999999999", "755555555555"] {
            let mut digits: Vec<u8> = prefix.bytes().map(|b| b - b'0').collect();
            digits.push(check_digit(&digits));
            let n = prefix;
            let m = modules(&digits);
            assert_eq!(m.len(), 95);
            assert_eq!(decode(&m), digits, "{n}");
        }
    }

    #[test]
    fn renders_at_the_widest_scale_that_fits() {
        let d = parse_ean13("4006381333931").unwrap();
        let total = 95 + 2 * QUIET;
        for (max, w) in [(300, total * 2), (150, total), (80, total.div_ceil(2))] {
            let rows = render(&d, max, 6, false).unwrap();
            assert_eq!(rows.len(), 6 + 3);
            assert!(rows.iter().all(|r| r.chars().count() == w), "width {max}");
            assert!(rows[rows.len() - 2].contains("4 006381 333931"));
        }
        assert!(render(&d, 40, 6, false).is_none());
        let colored = render(&d, 300, 2, true).unwrap();
        assert!(colored.iter().all(|r| r.starts_with("\x1b[38;5;16;48;5;231m")));
    }

    #[test]
    fn half_blocks_keep_every_module() {
        let d = parse_ean13("4006381333931").unwrap();
        let row: Vec<char> = render(&d, 80, 1, false).unwrap()[1].chars().collect();
        let back: Vec<bool> = row
            .iter()
            .flat_map(|c| match c {
                '█' => [true, true],
                '▌' => [true, false],
                '▐' => [false, true],
                _ => [false, false],
            })
            .collect();
        assert_eq!(&back[QUIET..QUIET + 95], modules(&d).as_slice());
    }
}
