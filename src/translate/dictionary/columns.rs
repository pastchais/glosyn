use csv::StringRecord;

pub(super) const STANDARD_COLUMNS: usize = 11;

#[derive(Clone, Copy)]
pub(super) struct Columns {
    pub phonetic: Option<usize>,
    pub translation: usize,
}

impl Columns {
    pub fn for_len(len: usize) -> Self {
        Self {
            phonetic: (len >= 3).then_some(1),
            translation: match len {
                STANDARD_COLUMNS.. => 3,
                3.. => 2,
                _ => 1,
            },
        }
    }

    pub fn from_header(record: &StringRecord) -> Option<Self> {
        if !record.get(0)?.trim().eq_ignore_ascii_case("word") {
            return None;
        }
        if let Some(translation) = column(record, &["translation"]) {
            return Some(Self {
                phonetic: column(record, &["phonetic"]),
                translation,
            });
        }
        let second = record.get(1)?.trim();
        ["phonetic", "definition", "meaning", "meanings"]
            .iter()
            .any(|name| second.eq_ignore_ascii_case(name))
            .then(|| Self::for_len(record.len()))
    }
}

pub(super) fn column(record: &StringRecord, names: &[&str]) -> Option<usize> {
    record.iter().position(|cell| {
        let cell = cell.trim();
        names.iter().any(|name| cell.eq_ignore_ascii_case(name))
    })
}

pub(super) fn cell(record: &StringRecord, column: Option<usize>) -> &str {
    column
        .and_then(|index| record.get(index))
        .unwrap_or("")
        .trim()
}
