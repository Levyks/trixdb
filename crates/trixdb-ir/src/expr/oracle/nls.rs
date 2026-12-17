//! Language and territory data the format models read, and the parameter text
//! (`NLS_DATE_LANGUAGE = FRENCH`) that selects it. Names and territory defaults
//! are what Oracle 23 Free reports for them.

use std::cell::RefCell;
use std::rc::Rc;

use trixdb_core::{DbError, FunctionFault};

#[derive(Debug)]
pub struct Language {
    pub name: &'static str,
    pub months: [&'static str; 12],
    pub month_abbreviations: [&'static str; 12],
    /// Monday first.
    pub days: [&'static str; 7],
    pub day_abbreviations: [&'static str; 7],
    /// Before noon, after noon.
    pub meridians: [&'static str; 2],
    /// Before and in the common era, without and with periods.
    pub eras: [&'static str; 4],
}

macro_rules! words {
    ($text:literal) => {{
        const COUNT: usize = count($text);
        const WORDS: [&str; COUNT] = split::<COUNT>($text);
        WORDS
    }};
}

const fn count(text: &str) -> usize {
    let bytes = text.as_bytes();
    let (mut i, mut n) = (0, 1);
    while i < bytes.len() {
        if bytes[i] == b'|' {
            n += 1;
        }
        i += 1;
    }
    n
}

const fn split<const N: usize>(text: &'static str) -> [&'static str; N] {
    let mut out = [""; N];
    let bytes = text.as_bytes();
    let (mut start, mut i, mut at) = (0, 0, 0);
    while i <= bytes.len() {
        if i == bytes.len() || bytes[i] == b'|' {
            let (_, tail) = bytes.split_at(start);
            let (word, _) = tail.split_at(i - start);
            out[at] = match std::str::from_utf8(word) {
                Ok(word) => word,
                Err(_) => panic!("names are UTF-8"),
            };
            at += 1;
            start = i + 1;
        }
        i += 1;
    }
    out
}

const ENGLISH: Language = Language {
    name: "AMERICAN",
    months: words!(
        "January|February|March|April|May|June|July|August|September|October|November|December"
    ),
    month_abbreviations: words!("Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec"),
    days: words!("Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday"),
    day_abbreviations: words!("Mon|Tue|Wed|Thu|Fri|Sat|Sun"),
    meridians: ["AM", "PM"],
    eras: ["BC", "AD", "B.C.", "A.D."],
};

const SPANISH: Language = Language {
    name: "SPANISH",
    months: words!(
        "Enero|Febrero|Marzo|Abril|Mayo|Junio|Julio|Agosto|Septiembre|Octubre|Noviembre|Diciembre"
    ),
    month_abbreviations: words!("Ene|Feb|Mar|Abr|May|Jun|Jul|Ago|Sep|Oct|Nov|Dic"),
    days: words!("Lunes|Martes|Miércoles|Jueves|Viernes|Sábado|Domingo"),
    day_abbreviations: words!("Lun|Mar|Mié|Jue|Vie|Sáb|Dom"),
    meridians: ["AM", "PM"],
    eras: ["AC", "DC", "A.C.", "D.C."],
};

const PORTUGUESE: Language = Language {
    name: "PORTUGUESE",
    months: words!(
        "Janeiro|Fevereiro|Março|Abril|Maio|Junho|Julho|Agosto|Setembro|Outubro|Novembro|Dezembro"
    ),
    month_abbreviations: words!("Jan|Fev|Mar|Abr|Mai|Jun|Jul|Ago|Set|Out|Nov|Dez"),
    days: words!("Segunda-Feira|Terça-Feira|Quarta-Feira|Quinta-Feira|Sexta-Feira|Sábado|Domingo"),
    day_abbreviations: words!("Seg|Ter|Qua|Qui|Sex|Sáb|Dom"),
    meridians: ["AM", "PM"],
    eras: ["AC", "DC", "A.C.", "D.C."],
};

static LANGUAGES: [Language; 8] = [
    ENGLISH,
    Language {
        name: "FRENCH",
        months: words!(
            "Janvier|Février|Mars|Avril|Mai|Juin|Juillet|Août|Septembre|Octobre|Novembre|Décembre"
        ),
        month_abbreviations: words!(
            "Janv.|Févr.|Mars|Avr.|Mai|Juin|Juil.|Août|Sept.|Oct.|Nov.|Déc."
        ),
        days: words!("Lundi|Mardi|Mercredi|Jeudi|Vendredi|Samedi|Dimanche"),
        day_abbreviations: words!("Lun.|Mar.|Mer.|Jeu.|Ven.|Sam.|Dim."),
        meridians: ["AM", "PM"],
        eras: ["AV.J.-C.", "APR.J.-C.", "AV.J.-C.", "APR.J.-C."],
    },
    Language {
        name: "GERMAN",
        months: words!(
            "Januar|Februar|März|April|Mai|Juni|Juli|August|September|Oktober|November|Dezember"
        ),
        month_abbreviations: words!("Jan|Feb|Mrz|Apr|Mai|Jun|Jul|Aug|Sep|Okt|Nov|Dez"),
        days: words!("Montag|Dienstag|Mittwoch|Donnerstag|Freitag|Samstag|Sonntag"),
        day_abbreviations: words!("Mo|Di|Mi|Do|Fr|Sa|So"),
        meridians: ["AM", "PM"],
        eras: ["V.CHR.", "N.CHR.", "V.CHR.", "N.CHR."],
    },
    SPANISH,
    Language {
        name: "LATIN AMERICAN SPANISH",
        ..SPANISH
    },
    Language {
        name: "ITALIAN",
        months: words!(
            "Gennaio|Febbraio|Marzo|Aprile|Maggio|Giugno|Luglio|Agosto|Settembre|Ottobre|Novembre|Dicembre"
        ),
        month_abbreviations: words!("Gen|Feb|Mar|Apr|Mag|Giu|Lug|Ago|Set|Ott|Nov|Dic"),
        days: words!("Lunedì|Martedì|Mercoledì|Giovedì|Venerdì|Sabato|Domenica"),
        day_abbreviations: words!("Lun|Mar|Mer|Gio|Ven|Sab|Dom"),
        meridians: ["AM", "PM"],
        eras: ["AC", "DC", "A.C.", "D.C."],
    },
    PORTUGUESE,
    Language {
        name: "BRAZILIAN PORTUGUESE",
        meridians: ["MANHÃ", "TARDE"],
        eras: ["A.C.", "D.C.", "A.C.", "D.C."],
        ..PORTUGUESE
    },
];

/// What a territory decides.
#[derive(Debug)]
pub struct Territory {
    pub name: &'static str,
    /// Monday is day one; otherwise Sunday is.
    pub week_starts_monday: bool,
    pub currency: &'static str,
    pub iso_currency: &'static str,
    pub dual_currency: &'static str,
    pub numeric_characters: &'static str,
    pub date_format: &'static str,
    pub timestamp_format: &'static str,
    pub timestamp_tz_format: &'static str,
    /// The models `DL`, `DS` and `TS` stand for.
    pub long_date: &'static str,
    pub short_date: &'static str,
    pub short_time: &'static str,
}

macro_rules! territory {
    ($name:literal, $monday:literal, $currency:literal, $iso:literal, $dual:literal,
     $numeric:literal, $date:literal, $time:literal, $long:literal, $short:literal, $ts:literal) => {
        Territory {
            name: $name,
            week_starts_monday: $monday,
            currency: $currency,
            iso_currency: $iso,
            dual_currency: $dual,
            numeric_characters: $numeric,
            date_format: $date,
            timestamp_format: concat!($date, " ", $time),
            timestamp_tz_format: concat!($date, " ", $time, " TZR"),
            long_date: $long,
            short_date: $short,
            short_time: $ts,
        }
    };
}

static TERRITORIES: [Territory; 13] = [
    territory!(
        "AMERICA",
        false,
        "$",
        "USD",
        "$",
        ".,",
        "DD-MON-RR",
        "HH.MI.SSXFF AM",
        "fmDay, Month dd, yyyy",
        "fmMM/DD/RRRR",
        "fmHH:fmMI:SS AM"
    ),
    territory!(
        "FRANCE",
        true,
        "€",
        "EUR",
        "€",
        ", ",
        "DD/MM/RR",
        "HH24:MI:SSXFF",
        "fmday dd month yyyy",
        "DD/MM/YYYY",
        "HH24:MI:SS"
    ),
    territory!(
        "GERMANY",
        true,
        "€",
        "EUR",
        "€",
        ",.",
        "DD.MM.RR",
        "HH24:MI:SSXFF",
        "fmDay, dd. Month yyyy",
        "DD.MM.RRRR",
        "HH24:MI:SS"
    ),
    territory!(
        "SPAIN",
        true,
        "€",
        "EUR",
        "€",
        ",.",
        "DD/MM/RR",
        "HH24:MI:SSXFF",
        "fmDay dd \"de\" Month \"de\" yyyy",
        "DD/MM/RRRR",
        "fmHH24:fmMI:SS"
    ),
    territory!(
        "ITALY",
        true,
        "€",
        "EUR",
        "€",
        ",.",
        "DD-MON-RR",
        "HH24:MI:SSXFF",
        "fmday dd month yyyy",
        "DD/MM/RRRR",
        "HH24:MI:SS"
    ),
    territory!(
        "PORTUGAL",
        false,
        "€",
        "EUR",
        "€",
        ",.",
        "RR.MM.DD",
        "HH24:MI:SSXFF",
        "fmday, dd \"de\" Month \"de\" yyyy",
        "DD-MM-RRRR",
        "HH24:MI:SS"
    ),
    territory!(
        "BRAZIL",
        false,
        "R$",
        "BRL",
        "Cr$",
        ",.",
        "DD/MM/RR",
        "HH24:MI:SSXFF",
        "fmday, dd \"de\" month \"de\" yyyy",
        "fmDD/MM/RRRR",
        "HH24:MI:SS"
    ),
    territory!(
        "UNITED KINGDOM",
        true,
        "£",
        "GBP",
        "€",
        ".,",
        "DD-MON-RR",
        "HH24.MI.SSXFF",
        "fmDay fmDD fmMonth yyyy",
        "DD/MM/YYYY",
        "HH24:MI:SS"
    ),
    territory!(
        "THE NETHERLANDS",
        true,
        "€",
        "EUR",
        "€",
        ",.",
        "DD-MM-RR",
        "HH24:MI:SSXFF",
        "fmday dd month yyyy",
        "fmDD-MM-RRRR",
        "fmHH24:fmMI:SS"
    ),
    territory!(
        "CANADA",
        false,
        "$",
        "CAD",
        "$",
        ", ",
        "RR-MM-DD",
        "HH24:MI:SSXFF",
        "fmday dd month yyyy",
        "RRRR-MM-DD",
        "HH24:MI:SS"
    ),
    territory!(
        "MEXICO",
        true,
        "$",
        "MXN",
        "$",
        ".,",
        "DD/MM/RR",
        "HH24:MI:SSXFF",
        "fmDay dd \"de\" Month \"de\" yyyy",
        "DD/MM/RRRR",
        "HH12:MI:SS AM"
    ),
    territory!(
        "SWITZERLAND",
        true,
        "SFr.",
        "CHF",
        "SF",
        ".'",
        "DD.MM.RR",
        "HH24:MI:SSXFF",
        "fmDay, dd. Month yyyy",
        "DD.MM.RRRR",
        "HH24:MI:SS"
    ),
    territory!(
        "JAPAN",
        false,
        "¥",
        "JPY",
        "\\",
        ".,",
        "RR-MM-DD",
        "HH24:MI:SSXFF",
        "fmYYYY\"年\"MM\"月\"DD\"日\" Day",
        "YYYY/MM/DD",
        "fmHH24:fmMI:SS"
    ),
];

pub fn language(name: &str) -> Option<&'static Language> {
    let name = name.trim();
    let name = if name.eq_ignore_ascii_case("ENGLISH") {
        "AMERICAN"
    } else {
        name
    };
    LANGUAGES
        .iter()
        .find(|language| language.name.eq_ignore_ascii_case(name))
}

pub fn territory(name: &str) -> Option<&'static Territory> {
    TERRITORIES
        .iter()
        .find(|territory| territory.name.eq_ignore_ascii_case(name.trim()))
}

/// The language-dependent settings of one conversion.
#[derive(Debug, Clone)]
pub struct Nls {
    pub decimal: char,
    pub group: char,
    pub currency: String,
    pub iso_currency: String,
    pub dual_currency: String,
    pub language: &'static Language,
    pub territory: &'static Territory,
}

impl Default for Nls {
    fn default() -> Self {
        let territory = &TERRITORIES[0];
        Self {
            decimal: '.',
            group: ',',
            currency: territory.currency.into(),
            iso_currency: territory.iso_currency.into(),
            dual_currency: territory.dual_currency.into(),
            language: &LANGUAGES[0],
            territory,
        }
    }
}

/// The decimal and group characters of an `NLS_NUMERIC_CHARACTERS` value.
pub fn numeric_characters(value: &str) -> Option<(char, char)> {
    let mut chars = value.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(decimal), Some(group), None)
            if decimal != group
                && !decimal.is_ascii_digit()
                && !group.is_ascii_digit()
                && !matches!(decimal, '+' | '-' | '<' | '>')
                && !matches!(group, '+' | '-' | '<' | '>') =>
        {
            Some((decimal, group))
        }
        _ => None,
    }
}

impl Nls {
    fn parse(text: &str) -> Result<Self, DbError> {
        let invalid = || DbError::Function(FunctionFault::NlsParameter);
        let mut nls = Self::default();
        let mut rest = text.trim_start();
        while !rest.is_empty() {
            let (name, value) = rest.split_once('=').ok_or_else(invalid)?;
            let value = value.trim_start();
            let (value, after) = if let Some(quoted) = value.strip_prefix('\'') {
                // A doubled quote inside is one quote.
                let mut end = None;
                let mut chars = quoted.char_indices().peekable();
                while let Some((at, c)) = chars.next() {
                    if c == '\'' {
                        if chars.peek().is_some_and(|(_, next)| *next == '\'') {
                            chars.next();
                        } else {
                            end = Some(at);
                            break;
                        }
                    }
                }
                let end = end.ok_or_else(invalid)?;
                (quoted[..end].replace("''", "'"), &quoted[end + 1..])
            } else {
                // An unquoted value runs to the next parameter's name.
                let end = value
                    .to_ascii_uppercase()
                    .find(" NLS_")
                    .unwrap_or(value.len());
                (value[..end].trim_end().to_string(), &value[end..])
            };
            nls.set(&name.trim().to_ascii_uppercase(), &value)
                .ok_or_else(invalid)?;
            rest = after.trim_start();
        }
        Ok(nls)
    }

    fn set(&mut self, name: &str, value: &str) -> Option<()> {
        match name {
            "NLS_NUMERIC_CHARACTERS" => (self.decimal, self.group) = numeric_characters(value)?,
            "NLS_CURRENCY" => self.currency = value.to_string(),
            "NLS_DUAL_CURRENCY" => self.dual_currency = value.to_string(),
            "NLS_ISO_CURRENCY" => {
                self.iso_currency = territory(value)?.iso_currency.to_string();
            }
            "NLS_DATE_LANGUAGE" | "NLS_LANGUAGE" => self.language = language(value)?,
            "NLS_TERRITORY" => self.territory = territory(value)?,
            "NLS_CALENDAR" if value.eq_ignore_ascii_case("GREGORIAN") => {}
            _ => return None,
        }
        Some(())
    }
}

thread_local! {
    static PARSED: RefCell<Option<(String, Rc<Nls>)>> = const { RefCell::new(None) };
}

/// The settings `text` names over the defaults. The last text is kept parsed,
/// because a statement passes the same one for every row.
pub(super) fn settings(text: &str) -> Result<Rc<Nls>, DbError> {
    PARSED.with_borrow_mut(|parsed| {
        if let Some((known, nls)) = parsed
            && known == text
        {
            return Ok(Rc::clone(nls));
        }
        let nls = Rc::new(Nls::parse(text)?);
        *parsed = Some((text.to_string(), Rc::clone(&nls)));
        Ok(nls)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameter_text_selects_characters_and_language() {
        let nls = Nls::parse("NLS_NUMERIC_CHARACTERS = ',.' nls_date_language=LATIN AMERICAN SPANISH NLS_CURRENCY='a''b'").unwrap();
        assert_eq!((nls.decimal, nls.group), (',', '.'));
        assert_eq!(nls.language.months[0], "Enero");
        assert_eq!(nls.currency, "a'b");
        assert!(Nls::parse("NLS_NUMERIC_CHARACTERS='..'").is_err());
        assert!(Nls::parse("NLS_FOO=1").is_err());
        assert!(Nls::parse("junk").is_err());
    }
}
