//! CLDR plural categories for whole numbers, by language.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Category {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

const ALL: [Category; 6] = [
    Category::Zero,
    Category::One,
    Category::Two,
    Category::Few,
    Category::Many,
    Category::Other,
];

impl Category {
    pub(super) fn name(self) -> &'static str {
        match self {
            Category::Zero => "zero",
            Category::One => "one",
            Category::Two => "two",
            Category::Few => "few",
            Category::Many => "many",
            Category::Other => "other",
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        ALL.into_iter().find(|category| category.name() == name)
    }
}

/// The category of `n` in the language of `tag`.
// One arm per rule of each language reads as the CLDR table does.
#[allow(clippy::match_same_arms, clippy::too_many_lines)]
pub(super) fn category(tag: &str, n: u128) -> Category {
    use Category::{Few, Many, One, Other, Two, Zero};
    let mut subtags = tag.split('-');
    let language = subtags.next().unwrap_or_default().to_ascii_lowercase();
    // Older and alternative codes follow the rule of the current one.
    let language = match language.as_str() {
        "sh" => "sr",
        "mo" => "ro",
        "ars" => "ar",
        "iw" => "he",
        "in" => "id",
        "prg" => "lv",
        other => other,
    };
    let european_portuguese =
        language == "pt" && subtags.any(|subtag| subtag.eq_ignore_ascii_case("PT"));
    let (ten, hundred) = (n % 10, n % 100);
    let ends_in_one = ten == 1 && hundred != 11;
    let ends_in_few = (2..=4).contains(&ten) && !(12..=14).contains(&hundred);
    match language {
        "ja" | "zh" | "ko" | "vi" | "th" | "id" | "ms" | "lo" | "my" | "km" | "yue" | "jv"
        | "jbo" | "bo" | "dz" | "ig" | "ii" | "kde" | "kea" | "lkt" | "nqo" | "sah" | "ses"
        | "sg" | "su" | "to" | "tpi" | "wo" | "yo" => Other,
        "pt" if european_portuguese && n == 1 => One,
        "pt" if european_portuguese => Other,
        "fr" | "pt" | "hi" | "bn" | "fa" | "am" | "as" | "doi" | "gu" | "kn" | "pcm" | "zu"
        | "ff" | "hy" | "kab" | "ak" | "bho" | "guw" | "ln" | "mg" | "nso" | "pa" | "ti" | "wa"
        | "si" => {
            if n <= 1 {
                One
            } else {
                Other
            }
        }
        "fil" | "tl" | "ceb" if (1..=3).contains(&n) || ![4, 6, 9].contains(&ten) => One,
        "fil" | "tl" | "ceb" => Other,
        "dsb" | "hsb" => match hundred {
            1 => One,
            2 => Two,
            3 | 4 => Few,
            _ => Other,
        },
        "gd" => match n {
            1 | 11 => One,
            2 | 12 => Two,
            3..=10 | 13..=19 => Few,
            _ => Other,
        },
        "br" if ten == 1 && ![11, 71, 91].contains(&hundred) => One,
        "br" if ten == 2 && ![12, 72, 92].contains(&hundred) => Two,
        "br" if [3, 4, 9].contains(&ten) && !matches!(hundred, 10..=19 | 70..=79 | 90..=99) => Few,
        "br" if n > 0 && n.is_multiple_of(1_000_000) => Many,
        "br" => Other,
        "se" | "sma" | "smi" | "smj" | "smn" | "sms" | "iu" | "naq" | "sat" => match n {
            1 => One,
            2 => Two,
            _ => Other,
        },
        "ksh" | "lag" => match n {
            0 => Zero,
            1 => One,
            _ => Other,
        },
        "cs" | "sk" => match n {
            1 => One,
            2..=4 => Few,
            _ => Other,
        },
        "pl" if n == 1 => One,
        "pl" if ends_in_few => Few,
        "pl" => Many,
        "ru" | "uk" | "be" if ends_in_one => One,
        "ru" | "uk" | "be" if ends_in_few => Few,
        "ru" | "uk" | "be" => Many,
        "sr" | "hr" | "bs" if ends_in_one => One,
        "sr" | "hr" | "bs" if ends_in_few => Few,
        "sr" | "hr" | "bs" => Other,
        "sl" => match hundred {
            1 => One,
            2 => Two,
            3 | 4 => Few,
            _ => Other,
        },
        "lt" if (11..=19).contains(&hundred) => Other,
        "lt" if ten == 1 => One,
        "lt" if ten >= 2 => Few,
        "lt" => Other,
        "lv" if ten == 0 || (11..=19).contains(&hundred) => Zero,
        "lv" if ends_in_one => One,
        "lv" => Other,
        "ro" if n == 1 => One,
        "ro" if n == 0 || (1..=19).contains(&hundred) => Few,
        "ro" => Other,
        "ar" => match (n, hundred) {
            (0, _) => Zero,
            (1, _) => One,
            (2, _) => Two,
            (_, 3..=10) => Few,
            (_, 11..=99) => Many,
            _ => Other,
        },
        "he" => match n {
            1 => One,
            2 => Two,
            _ => Other,
        },
        "ga" => match n {
            1 => One,
            2 => Two,
            3..=6 => Few,
            7..=10 => Many,
            _ => Other,
        },
        "cy" => match n {
            0 => Zero,
            1 => One,
            2 => Two,
            3 => Few,
            6 => Many,
            _ => Other,
        },
        "mt" => match (n, hundred) {
            (1, _) => One,
            (2, _) => Two,
            (0, _) | (_, 3..=10) => Few,
            (_, 11..=19) => Many,
            _ => Other,
        },
        "is" | "mk" if ends_in_one => One,
        "is" | "mk" => Other,
        _ if n == 1 => One,
        _ => Other,
    }
}

/// The categories a catalog of this language has to write.
pub(super) fn required(tag: &str) -> Vec<Category> {
    // Small numbers, and a million for the languages that treat it apart.
    let mut found: Vec<Category> = (0..=200)
        .chain([1_000_000])
        .map(|n| category(tag, n))
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::Category::{Few, Many, One, Other, Two, Zero};
    use super::{category, required};

    #[test]
    fn plural_vectors() {
        for (tag, n, expected) in [
            ("en", 0, Other),
            ("en", 1, One),
            ("en", 2, Other),
            ("en", 21, Other),
            ("sk", 0, Other),
            ("sk-SK", 1, One),
            ("sk", 2, Few),
            ("sk", 4, Few),
            ("sk", 5, Other),
            ("sk", 22, Other),
            ("pl", 0, Many),
            ("pl", 1, One),
            ("pl", 2, Few),
            ("pl", 5, Many),
            ("pl", 12, Many),
            ("pl", 14, Many),
            ("pl", 21, Many),
            ("pl", 22, Few),
            ("pl", 112, Many),
            ("ar", 0, Zero),
            ("ar", 1, One),
            ("ar", 2, Two),
            ("ar", 3, Few),
            ("ar", 10, Few),
            ("ar", 11, Many),
            ("ar", 99, Many),
            ("ar", 100, Other),
            ("ar", 102, Other),
            ("ar", 103, Few),
            ("fr", 0, One),
            ("pt-BR", 0, One),
            ("pt-PT", 0, Other),
            ("ru", 21, One),
            ("ru", 11, Many),
            ("lt", 21, One),
            ("lt", 12, Other),
            ("lv", 10, Zero),
            ("ro", 101, Few),
            ("ro", 20, Other),
            ("yue", 1, Other),
            ("wo", 1, Other),
            ("am", 0, One),
            ("am", 1, One),
            ("am", 2, Other),
            ("hy", 0, One),
            ("pa", 0, One),
            ("si", 1, One),
            ("si", 2, Other),
            ("fil", 0, One),
            ("fil", 3, One),
            ("fil", 4, Other),
            ("tl", 16, Other),
            ("ceb", 19, Other),
            ("ceb", 11, One),
            ("dsb", 101, One),
            ("hsb", 2, Two),
            ("hsb", 104, Few),
            ("hsb", 5, Other),
            ("hsb", 0, Other),
            ("gd", 11, One),
            ("gd", 12, Two),
            ("gd", 3, Few),
            ("gd", 19, Few),
            ("gd", 20, Other),
            ("gd", 0, Other),
            ("br", 1, One),
            ("br", 11, Other),
            ("br", 71, Other),
            ("br", 91, Other),
            ("br", 21, One),
            ("br", 2, Two),
            ("br", 12, Other),
            ("br", 72, Other),
            ("br", 3, Few),
            ("br", 9, Few),
            ("br", 13, Other),
            ("br", 79, Other),
            ("br", 99, Other),
            ("br", 1_000_000, Many),
            ("br", 0, Other),
            ("se", 1, One),
            ("naq", 2, Two),
            ("sat", 3, Other),
            ("ksh", 0, Zero),
            ("lag", 1, One),
            ("lag", 2, Other),
            ("sh", 22, Few),
            ("mo", 101, Few),
            ("ars", 11, Many),
            ("iw", 2, Two),
            ("in", 1, Other),
            ("prg", 10, Zero),
        ] {
            assert_eq!(category(tag, n), expected, "{tag} {n}");
        }
    }

    #[test]
    fn required_categories_come_from_the_rule() {
        assert_eq!(required("ja"), [Other]);
        assert_eq!(required("en"), [One, Other]);
        assert_eq!(required("sk"), [One, Few, Other]);
        assert_eq!(required("pl"), [One, Few, Many]);
        assert_eq!(required("ar"), [Zero, One, Two, Few, Many, Other]);
        assert_eq!(required("br"), [One, Two, Few, Many, Other]);
    }
}
