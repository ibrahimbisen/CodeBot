const SLICE_OF_KEY_PICTURE: u8 = 5;
const SEQUENCE_PARAMETERS: u8 = 7;
const PICTURE_PARAMETERS: u8 = 8;
const ACCESS_UNIT_DELIMITER: u8 = 9;

pub fn units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= stream.len() {
        if stream[at] == 0 && stream[at + 1] == 0 && stream[at + 2] == 1 {
            starts.push((at, at + 3));
            at += 3;
        } else {
            at += 1;
        }
    }
    let mut found = Vec::with_capacity(starts.len());
    for (index, (_, begin)) in starts.iter().enumerate() {
        let mut end = starts.get(index + 1).map_or(stream.len(), |(code, _)| *code);
        while end > *begin && stream[end - 1] == 0 {
            end -= 1;
        }
        if end > *begin {
            found.push(&stream[*begin..end]);
        }
    }
    found
}

fn kind(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |byte| byte & 0x1F)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Picture {
    pub key: bool,
    pub sequence: Option<Vec<u8>>,
    pub parameters: Option<Vec<u8>>,
    pub data: Vec<u8>,
}

pub fn picture(stream: &[u8]) -> Picture {
    let mut picture = Picture::default();
    for unit in units(stream) {
        match kind(unit) {
            SEQUENCE_PARAMETERS => picture.sequence = Some(unit.to_vec()),
            PICTURE_PARAMETERS => picture.parameters = Some(unit.to_vec()),
            ACCESS_UNIT_DELIMITER => {}
            other => {
                picture.key |= other == SLICE_OF_KEY_PICTURE;
                picture.data.extend_from_slice(&(unit.len() as u32).to_be_bytes());
                picture.data.extend_from_slice(unit);
            }
        }
    }
    picture
}

pub fn description(sequence: &[u8], parameters: &[u8]) -> Option<Vec<u8>> {
    if sequence.len() < 4 || parameters.is_empty() {
        return None;
    }
    let sequence_length = u16::try_from(sequence.len()).ok()?;
    let parameters_length = u16::try_from(parameters.len()).ok()?;
    let mut record = vec![1, sequence[1], sequence[2], sequence[3], 0xFF, 0xE1];
    record.extend_from_slice(&sequence_length.to_be_bytes());
    record.extend_from_slice(sequence);
    record.push(1);
    record.extend_from_slice(&parameters_length.to_be_bytes());
    record.extend_from_slice(parameters);
    if matches!(sequence[1], 100 | 110 | 122 | 144) {
        record.extend_from_slice(&[0xFD, 0xF8, 0xF8, 0]);
    }
    Some(record)
}

pub fn annex_b(description: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let mut stream = Vec::with_capacity(description.len() + data.len() + 16);
    if description.len() >= 8 {
        let sequence_length = usize::from(u16::from_be_bytes([description[6], description[7]]));
        let sequence = description.get(8..8 + sequence_length)?;
        let after = 8 + sequence_length;
        let parameters_length = usize::from(u16::from_be_bytes([*description.get(after + 1)?, *description.get(after + 2)?]));
        let parameters = description.get(after + 3..after + 3 + parameters_length)?;
        for unit in [sequence, parameters] {
            stream.extend_from_slice(&[0, 0, 0, 1]);
            stream.extend_from_slice(unit);
        }
    }
    let mut at = 0;
    while at + 4 <= data.len() {
        let length = u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
        let unit = data.get(at + 4..at + 4 + length)?;
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(unit);
        at += 4 + length;
    }
    Some(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEQUENCE: [u8; 6] = [0x67, 100, 0x00, 0x28, 0xAC, 0x2B];
    const PARAMETERS: [u8; 3] = [0x68, 0xEE, 0x3C];

    fn key_stream() -> Vec<u8> {
        let mut stream = vec![0, 0, 0, 1, 0x09, 0x10];
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(&SEQUENCE);
        stream.extend_from_slice(&[0, 0, 1]);
        stream.extend_from_slice(&PARAMETERS);
        stream.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x21]);
        stream
    }

    #[test]
    fn a_key_picture_gives_its_parameters_and_units_with_a_length() {
        let found = picture(&key_stream());
        assert!(found.key);
        assert_eq!(found.sequence.as_deref(), Some(&SEQUENCE[..]));
        assert_eq!(found.parameters.as_deref(), Some(&PARAMETERS[..]));
        assert_eq!(found.data, vec![0, 0, 0, 5, 0x65, 0x88, 0x84, 0x00, 0x21]);
    }

    #[test]
    fn a_picture_between_key_pictures_is_not_a_key_picture() {
        let found = picture(&[0, 0, 1, 0x41, 0x9A, 0x00, 0x00, 0, 0, 1, 0x41, 0x9B]);
        assert!(!found.key);
        assert_eq!(found.sequence, None);
        assert_eq!(found.data, vec![0, 0, 0, 2, 0x41, 0x9A, 0, 0, 0, 2, 0x41, 0x9B]);
        assert_eq!(picture(&[1, 2, 3]), Picture::default());
    }

    #[test]
    fn the_description_is_the_record_that_the_viewer_reads() {
        let record = description(&SEQUENCE, &PARAMETERS).expect("a record");
        assert_eq!(&record[..6], &[1, 100, 0x00, 0x28, 0xFF, 0xE1]);
        assert_eq!(u16::from_be_bytes([record[6], record[7]]), 6);
        assert_eq!(&record[8..14], &SEQUENCE);
        assert_eq!(&record[14..17], &[1, 0, 3]);
        assert_eq!(&record[17..20], &PARAMETERS);
        assert_eq!(&record[20..], &[0xFD, 0xF8, 0xF8, 0]);
        assert_eq!(description(&[0x67, 66, 0, 30], &PARAMETERS).expect("a record").len(), 6 + 2 + 4 + 3 + 3);
        assert_eq!(description(&[0x67], &PARAMETERS), None);
    }

    #[test]
    fn the_record_and_the_units_go_back_to_a_stream_with_start_codes() {
        let found = picture(&key_stream());
        let record = description(found.sequence.as_deref().expect("sps"), found.parameters.as_deref().expect("pps")).expect("a record");
        let stream = annex_b(&record, &found.data).expect("a stream");
        let again = picture(&stream);
        assert_eq!(again, found);
        assert_eq!(annex_b(&[], &[0, 0, 0, 9, 1]), None);
    }
}
