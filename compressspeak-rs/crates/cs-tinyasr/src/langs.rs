//! Libellés de langues / variantes TinyASR (fr, en, de, es).

use crate::catalog::{base_language, codes_equal, is_helper, normalize_code, ModelEntry};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone)]
pub struct LanguageRow {
    pub base: String,
    pub codes: Vec<String>,
    pub default_code: String,
}

pub fn language_rows(
    resolved: &HashMap<String, ModelEntry>,
    catalog_order: &[ModelEntry],
    app_lang: &str,
    system_langs: &[String],
) -> Vec<LanguageRow> {
    let mut first_code: HashMap<String, String> = HashMap::new();
    let mut codes_by_base: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut file_order: Vec<String> = Vec::new();

    for e in catalog_order {
        if e.languages.iter().any(|c| is_helper(c)) {
            continue;
        }
        for code in &e.languages {
            if crate::catalog::lookup(resolved, code).is_none() {
                continue;
            }
            let base = base_language(code);
            first_code.entry(base.clone()).or_insert_with(|| code.clone());
            let list = codes_by_base.entry(base.clone()).or_default();
            if !list.iter().any(|c| codes_equal(c, code)) {
                list.push(code.clone());
            }
            if !file_order.iter().any(|b| b == &base) {
                file_order.push(base);
            }
        }
    }

    let mut preferred: Vec<String> = Vec::new();
    let push_pref = |preferred: &mut Vec<String>, raw: &str| {
        let b = base_language(raw);
        if codes_by_base.contains_key(&b) && !preferred.iter().any(|x| x == &b) {
            preferred.push(b);
        }
    };
    push_pref(&mut preferred, app_lang);
    for s in system_langs {
        push_pref(&mut preferred, s);
    }
    for b in &file_order {
        if !preferred.iter().any(|x| x == b) {
            preferred.push(b.clone());
        }
    }

    preferred
        .into_iter()
        .filter_map(|base| {
            let codes = codes_by_base.get(&base)?.clone();
            let default_code = first_code
                .get(&base)
                .cloned()
                .unwrap_or_else(|| codes[0].clone());
            Some(LanguageRow {
                base,
                codes,
                default_code,
            })
        })
        .collect()
}

pub fn display_name(base: &str, ui_lang: &str) -> String {
    let table = match ui_lang {
        "en" => NAMES_EN,
        "de" => NAMES_DE,
        "es" => NAMES_ES,
        _ => NAMES_FR,
    };
    table
        .iter()
        .find(|(c, _)| *c == base)
        .map(|(_, n)| (*n).to_string())
        .unwrap_or_else(|| base.to_string())
}

pub fn variant_label(code: &str, ui_lang: &str) -> String {
    let n = normalize_code(code);
    let suffix = n.split_once('-').map(|(_, s)| s).unwrap_or("");
    if suffix.is_empty() {
        return String::new();
    }
    let key = suffix.replace('-', " ");
    let labels = match ui_lang {
        "en" => VARIANTS_EN,
        "de" => VARIANTS_DE,
        "es" => VARIANTS_ES,
        _ => VARIANTS_FR,
    };
    if let Some((_, lab)) = labels.iter().find(|(k, _)| *k == suffix || *k == key) {
        return (*lab).to_string();
    }
    suffix
        .split('-')
        .map(|p| {
            if p.len() == 4 {
                let mut c = p.chars();
                match c.next() {
                    Some(f) => format!("{}{}", f.to_uppercase(), c.as_str().to_ascii_lowercase()),
                    None => p.to_string(),
                }
            } else {
                p.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn row_label(row: &LanguageRow, selected: &str, ui_lang: &str) -> String {
    let name = display_name(&row.base, ui_lang);
    if row.codes.len() <= 1 {
        return name;
    }
    let v = variant_label(selected, ui_lang);
    if v.is_empty() {
        name
    } else {
        format!("{name} ({v})")
    }
}

const NAMES_FR: &[(&str, &str)] = &[
    ("af", "Afrikaans"),
    ("am", "Amharique"),
    ("ar", "Arabe"),
    ("as", "Assamais"),
    ("az", "Azéri"),
    ("ba", "Bachkir"),
    ("be", "Biélorusse"),
    ("bg", "Bulgare"),
    ("bn", "Bengali"),
    ("bs", "Bosnien"),
    ("cs", "Tchèque"),
    ("da", "Danois"),
    ("de", "Allemand"),
    ("el", "Grec"),
    ("en", "Anglais"),
    ("es", "Espagnol"),
    ("et", "Estonien"),
    ("fa", "Persan"),
    ("fi", "Finnois"),
    ("fr", "Français"),
    ("gu", "Gujarati"),
    ("he", "Hébreu"),
    ("hi", "Hindi"),
    ("hr", "Croate"),
    ("hu", "Hongrois"),
    ("hy", "Arménien"),
    ("id", "Indonésien"),
    ("is", "Islandais"),
    ("it", "Italien"),
    ("ja", "Japonais"),
    ("ka", "Géorgien"),
    ("kk", "Kazakh"),
    ("km", "Khmer"),
    ("kn", "Kannada"),
    ("ko", "Coréen"),
    ("ku", "Kurde"),
    ("ky", "Kirghiz"),
    ("lo", "Lao"),
    ("lt", "Lituanien"),
    ("lv", "Letton"),
    ("mk", "Macédonien"),
    ("ml", "Malayalam"),
    ("mn", "Mongol"),
    ("mr", "Marathi"),
    ("ms", "Malais"),
    ("my", "Birman"),
    ("nl", "Néerlandais"),
    ("no", "Norvégien"),
    ("or", "Odia"),
    ("pa", "Pendjabi"),
    ("pl", "Polonais"),
    ("pt", "Portugais"),
    ("ro", "Roumain"),
    ("ru", "Russe"),
    ("si", "Cingalais"),
    ("sk", "Slovaque"),
    ("sl", "Slovène"),
    ("sq", "Albanais"),
    ("sr", "Serbe"),
    ("sv", "Suédois"),
    ("ta", "Tamoul"),
    ("te", "Télougou"),
    ("tg", "Tadjik"),
    ("th", "Thaï"),
    ("tk", "Turkmène"),
    ("tr", "Turc"),
    ("tt", "Tatar"),
    ("uk", "Ukrainien"),
    ("ur", "Ourdou"),
    ("uz", "Ouzbek"),
    ("vi", "Vietnamien"),
    ("yue", "Cantonais"),
    ("zh", "Chinois"),
];

const NAMES_EN: &[(&str, &str)] = &[
    ("af", "Afrikaans"),
    ("am", "Amharic"),
    ("ar", "Arabic"),
    ("as", "Assamese"),
    ("az", "Azerbaijani"),
    ("ba", "Bashkir"),
    ("be", "Belarusian"),
    ("bg", "Bulgarian"),
    ("bn", "Bengali"),
    ("bs", "Bosnian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("de", "German"),
    ("el", "Greek"),
    ("en", "English"),
    ("es", "Spanish"),
    ("et", "Estonian"),
    ("fa", "Persian"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("gu", "Gujarati"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hr", "Croatian"),
    ("hu", "Hungarian"),
    ("hy", "Armenian"),
    ("id", "Indonesian"),
    ("is", "Icelandic"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ka", "Georgian"),
    ("kk", "Kazakh"),
    ("km", "Khmer"),
    ("kn", "Kannada"),
    ("ko", "Korean"),
    ("ku", "Kurdish"),
    ("ky", "Kyrgyz"),
    ("lo", "Lao"),
    ("lt", "Lithuanian"),
    ("lv", "Latvian"),
    ("mk", "Macedonian"),
    ("ml", "Malayalam"),
    ("mn", "Mongolian"),
    ("mr", "Marathi"),
    ("ms", "Malay"),
    ("my", "Burmese"),
    ("nl", "Dutch"),
    ("no", "Norwegian"),
    ("or", "Odia"),
    ("pa", "Punjabi"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("si", "Sinhala"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("sq", "Albanian"),
    ("sr", "Serbian"),
    ("sv", "Swedish"),
    ("ta", "Tamil"),
    ("te", "Telugu"),
    ("tg", "Tajik"),
    ("th", "Thai"),
    ("tk", "Turkmen"),
    ("tr", "Turkish"),
    ("tt", "Tatar"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("uz", "Uzbek"),
    ("vi", "Vietnamese"),
    ("yue", "Cantonese"),
    ("zh", "Chinese"),
];

const NAMES_DE: &[(&str, &str)] = &[
    ("af", "Afrikaans"),
    ("am", "Amharisch"),
    ("ar", "Arabisch"),
    ("as", "Assamesisch"),
    ("az", "Aserbaidschanisch"),
    ("ba", "Baschkirisch"),
    ("be", "Belarussisch"),
    ("bg", "Bulgarisch"),
    ("bn", "Bengalisch"),
    ("bs", "Bosnisch"),
    ("cs", "Tschechisch"),
    ("da", "Dänisch"),
    ("de", "Deutsch"),
    ("el", "Griechisch"),
    ("en", "Englisch"),
    ("es", "Spanisch"),
    ("et", "Estnisch"),
    ("fa", "Persisch"),
    ("fi", "Finnisch"),
    ("fr", "Französisch"),
    ("gu", "Gujarati"),
    ("he", "Hebräisch"),
    ("hi", "Hindi"),
    ("hr", "Kroatisch"),
    ("hu", "Ungarisch"),
    ("hy", "Armenisch"),
    ("id", "Indonesisch"),
    ("is", "Isländisch"),
    ("it", "Italienisch"),
    ("ja", "Japanisch"),
    ("ka", "Georgisch"),
    ("kk", "Kasachisch"),
    ("km", "Khmer"),
    ("kn", "Kannada"),
    ("ko", "Koreanisch"),
    ("ku", "Kurdisch"),
    ("ky", "Kirgisisch"),
    ("lo", "Laotisch"),
    ("lt", "Litauisch"),
    ("lv", "Lettisch"),
    ("mk", "Mazedonisch"),
    ("ml", "Malayalam"),
    ("mn", "Mongolisch"),
    ("mr", "Marathi"),
    ("ms", "Malaiisch"),
    ("my", "Birmanisch"),
    ("nl", "Niederländisch"),
    ("no", "Norwegisch"),
    ("or", "Odia"),
    ("pa", "Punjabi"),
    ("pl", "Polnisch"),
    ("pt", "Portugiesisch"),
    ("ro", "Rumänisch"),
    ("ru", "Russisch"),
    ("si", "Singhalesisch"),
    ("sk", "Slowakisch"),
    ("sl", "Slowenisch"),
    ("sq", "Albanisch"),
    ("sr", "Serbisch"),
    ("sv", "Schwedisch"),
    ("ta", "Tamil"),
    ("te", "Telugu"),
    ("tg", "Tadschikisch"),
    ("th", "Thai"),
    ("tk", "Turkmenisch"),
    ("tr", "Türkisch"),
    ("tt", "Tatarisch"),
    ("uk", "Ukrainisch"),
    ("ur", "Urdu"),
    ("uz", "Usbekisch"),
    ("vi", "Vietnamesisch"),
    ("yue", "Kantonesisch"),
    ("zh", "Chinesisch"),
];

const NAMES_ES: &[(&str, &str)] = &[
    ("af", "Afrikáans"),
    ("am", "Amárico"),
    ("ar", "Árabe"),
    ("as", "Asamés"),
    ("az", "Azerbaiyano"),
    ("ba", "Baskir"),
    ("be", "Bielorruso"),
    ("bg", "Búlgaro"),
    ("bn", "Bengalí"),
    ("bs", "Bosnio"),
    ("cs", "Checo"),
    ("da", "Danés"),
    ("de", "Alemán"),
    ("el", "Griego"),
    ("en", "Inglés"),
    ("es", "Español"),
    ("et", "Estonio"),
    ("fa", "Persa"),
    ("fi", "Finés"),
    ("fr", "Francés"),
    ("gu", "Guyaratí"),
    ("he", "Hebreo"),
    ("hi", "Hindi"),
    ("hr", "Croata"),
    ("hu", "Húngaro"),
    ("hy", "Armenio"),
    ("id", "Indonesio"),
    ("is", "Islandés"),
    ("it", "Italiano"),
    ("ja", "Japonés"),
    ("ka", "Georgiano"),
    ("kk", "Kazajo"),
    ("km", "Jemer"),
    ("kn", "Canarés"),
    ("ko", "Coreano"),
    ("ku", "Kurdo"),
    ("ky", "Kirguís"),
    ("lo", "Lao"),
    ("lt", "Lituano"),
    ("lv", "Letón"),
    ("mk", "Macedonio"),
    ("ml", "Malayalam"),
    ("mn", "Mongol"),
    ("mr", "Maratí"),
    ("ms", "Malayo"),
    ("my", "Birmano"),
    ("nl", "Neerlandés"),
    ("no", "Noruego"),
    ("or", "Odia"),
    ("pa", "Panyabí"),
    ("pl", "Polaco"),
    ("pt", "Portugués"),
    ("ro", "Rumano"),
    ("ru", "Ruso"),
    ("si", "Cingalés"),
    ("sk", "Eslovaco"),
    ("sl", "Esloveno"),
    ("sq", "Albanés"),
    ("sr", "Serbio"),
    ("sv", "Sueco"),
    ("ta", "Tamil"),
    ("te", "Télugu"),
    ("tg", "Tayiko"),
    ("th", "Tailandés"),
    ("tk", "Turcomano"),
    ("tr", "Turco"),
    ("tt", "Tártaro"),
    ("uk", "Ucraniano"),
    ("ur", "Urdu"),
    ("uz", "Uzbeko"),
    ("vi", "Vietnamita"),
    ("yue", "Cantonés"),
    ("zh", "Chino"),
];

const VARIANTS_FR: &[(&str, &str)] = &[
    ("latn", "latin"),
    ("cyrl", "cyrillique"),
    ("deva", "devanagari"),
    ("hans", "simplifié"),
    ("hant", "traditionnel"),
    ("hira", "hiragana"),
    ("kana", "katakana"),
    ("bokmål", "bokmål"),
    ("bokmal", "bokmål"),
    ("nynorsk", "nynorsk"),
    ("kurmanji", "kurmandji"),
    ("sorani", "sorani"),
    ("latin-russian", "latin, russe"),
    ("eg", "Égypte"),
    ("levantine", "levantin"),
    ("gulf", "Golfe"),
    ("iq", "Irak"),
    ("ma", "Maroc"),
    ("dz", "Algérie"),
    ("tn", "Tunisie"),
    ("ly", "Libye"),
    ("sd", "Soudan"),
    ("ye", "Yémen"),
    ("mr", "Mauritanie"),
];

const VARIANTS_EN: &[(&str, &str)] = &[
    ("latn", "Latin"),
    ("cyrl", "Cyrillic"),
    ("deva", "Devanagari"),
    ("hans", "Simplified"),
    ("hant", "Traditional"),
    ("hira", "Hiragana"),
    ("kana", "Katakana"),
    ("bokmål", "Bokmål"),
    ("bokmal", "Bokmål"),
    ("nynorsk", "Nynorsk"),
    ("kurmanji", "Kurmanji"),
    ("sorani", "Sorani"),
    ("latin-russian", "Latin, Russian"),
    ("eg", "Egypt"),
    ("levantine", "Levantine"),
    ("gulf", "Gulf"),
    ("iq", "Iraq"),
    ("ma", "Morocco"),
    ("dz", "Algeria"),
    ("tn", "Tunisia"),
    ("ly", "Libya"),
    ("sd", "Sudan"),
    ("ye", "Yemen"),
    ("mr", "Mauritania"),
];

const VARIANTS_DE: &[(&str, &str)] = &[
    ("latn", "Latein"),
    ("cyrl", "Kyrillisch"),
    ("deva", "Devanagari"),
    ("hans", "Vereinfacht"),
    ("hant", "Traditionell"),
    ("hira", "Hiragana"),
    ("kana", "Katakana"),
    ("bokmål", "Bokmål"),
    ("bokmal", "Bokmål"),
    ("nynorsk", "Nynorsk"),
    ("kurmanji", "Kurmandschi"),
    ("sorani", "Sorani"),
    ("latin-russian", "Latein, Russisch"),
    ("eg", "Ägypten"),
    ("levantine", "Levantinisch"),
    ("gulf", "Golf"),
    ("iq", "Irak"),
    ("ma", "Marokko"),
    ("dz", "Algerien"),
    ("tn", "Tunesien"),
    ("ly", "Libyen"),
    ("sd", "Sudan"),
    ("ye", "Jemen"),
    ("mr", "Mauretanien"),
];

const VARIANTS_ES: &[(&str, &str)] = &[
    ("latn", "latino"),
    ("cyrl", "cirílico"),
    ("deva", "devanagari"),
    ("hans", "simplificado"),
    ("hant", "tradicional"),
    ("hira", "hiragana"),
    ("kana", "katakana"),
    ("bokmål", "bokmål"),
    ("bokmal", "bokmål"),
    ("nynorsk", "nynorsk"),
    ("kurmanji", "kurmanji"),
    ("sorani", "sorani"),
    ("latin-russian", "latino, ruso"),
    ("eg", "Egipto"),
    ("levantine", "levantino"),
    ("gulf", "Golfo"),
    ("iq", "Irak"),
    ("ma", "Marruecos"),
    ("dz", "Argelia"),
    ("tn", "Túnez"),
    ("ly", "Libia"),
    ("sd", "Sudán"),
    ("ye", "Yemen"),
    ("mr", "Mauritania"),
];
