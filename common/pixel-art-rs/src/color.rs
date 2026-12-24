use anyhow::{Result, ensure};

/// Unpremultiplied sRGB plus alpha. Transparent pixels always have zero RGB.
pub type Rgba8 = [u8; 4];

pub fn parse_color(value: &str) -> Result<Rgba8> {
    if value == "transparent" {
        return Ok([0; 4]);
    }
    ensure!(
        value != ".",
        "Use transparent for a color. The '.' symbol is only valid in grid rows"
    );
    let (rgb, alpha) = value.split_once('/').unwrap_or((value, "FF"));
    ensure!(
        alpha.len() == 2 && alpha.bytes().all(|c| c.is_ascii_hexdigit()),
        "Alpha must be 2-digit hex 00-FF, e.g. #4FC3F7/80"
    );
    ensure!(
        rgb.len() == 7 && rgb.starts_with('#') && rgb[1..].bytes().all(|c| c.is_ascii_hexdigit()),
        "Expected #RRGGBB, #RRGGBB/AA or transparent"
    );
    let alpha = u8::from_str_radix(alpha, 16)?;
    if alpha == 0 {
        return Ok([0; 4]);
    }
    Ok([
        u8::from_str_radix(&rgb[1..3], 16)?,
        u8::from_str_radix(&rgb[3..5], 16)?,
        u8::from_str_radix(&rgb[5..7], 16)?,
        alpha,
    ])
}

pub fn color_text([r, g, b, a]: Rgba8) -> String {
    match a {
        0 => "transparent".into(),
        255 => format!("#{r:02X}{g:02X}{b:02X}"),
        _ => format!("#{r:02X}{g:02X}{b:02X}/{a:02X}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_literals_round_trip() {
        for (input, expected) in [
            ("#AB00cd", "#AB00CD"),
            ("#abcdef/FF", "#ABCDEF"),
            ("#4fc3f7/80", "#4FC3F7/80"),
            ("#aabbcc/00", "transparent"),
            ("transparent", "transparent"),
        ] {
            let rgba = parse_color(input).unwrap();
            assert_eq!(color_text(rgba), expected);
            assert_eq!(parse_color(expected).unwrap(), rgba);
        }
    }

    #[test]
    fn rejects_ambiguous_alpha_and_non_ascii_digits() {
        for input in [
            "#123",
            "#12345678",
            "#123456/0.5",
            "#123456/50%",
            "#123456/+A",
            "#123456/FF/AA",
            "#123456/",
            "#+11234",
            " #123456",
            "#A汉BC",
            "白白!",
        ] {
            assert!(parse_color(input).is_err(), "{input}");
        }
    }
}
