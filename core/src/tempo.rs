//! How fast songs are and in which key. Spotify's own apps get this together
//! with other details of a track; it is not documented, so whatever looks
//! different from what is known is left out.

use std::collections::HashMap;

use librespot_protocol::extended_metadata::{BatchedEntityRequest, EntityRequest, ExtensionQuery};
use librespot_protocol::extension_kind::ExtensionKind;
use protobuf::{CodedInputStream, EnumOrUnknown};
use serde::{Deserialize, Serialize};

use crate::client::BATCH;
use crate::{Client, Result};

/// AUDIO_ATTRIBUTES_V2, which is newer than the list of known kinds.
const KIND: i32 = 222;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tempo {
    pub bpm: f32,
    /// Such as "D# major", or empty.
    pub key: String,
    /// The key as DJs write it, such as "5B", or empty.
    pub camelot: String,
}

enum Value {
    Number(u64),
    Double(f64),
    Bytes(Vec<u8>),
    Float(f32),
}

/// The fields of a message, in their order.
fn fields(bytes: &[u8]) -> Option<Vec<(u32, Value)>> {
    let mut stream = CodedInputStream::from_bytes(bytes);
    let mut fields = Vec::new();
    while let Some(tag) = stream.read_raw_tag_or_eof().ok()? {
        let value = match tag & 7 {
            0 => Value::Number(stream.read_uint64().ok()?),
            1 => Value::Double(stream.read_double().ok()?),
            2 => Value::Bytes(stream.read_bytes().ok()?),
            5 => Value::Float(stream.read_float().ok()?),
            _ => return None,
        };
        fields.push((tag >> 3, value));
    }
    Some(fields)
}

fn text(bytes: Vec<u8>) -> String {
    let text = String::from_utf8(bytes).unwrap_or_default();
    // These are short names. Anything else is not what it seems to be.
    if text.len() <= 8 {
        text
    } else {
        String::new()
    }
}

fn parse(bytes: &[u8]) -> Option<Tempo> {
    let mut tempo = Tempo::default();
    for (field, value) in fields(bytes)? {
        match (field, value) {
            (1, Value::Double(bpm)) => tempo.bpm = bpm as f32,
            (1, Value::Float(bpm)) => tempo.bpm = bpm,
            (2, Value::Bytes(key)) => {
                let (mut name, mut mode) = (String::new(), "");
                for (field, value) in fields(&key).unwrap_or_default() {
                    match (field, value) {
                        (1, Value::Bytes(bytes)) => name = text(bytes),
                        (2, Value::Number(1)) => mode = "minor",
                        (2, Value::Number(2)) => mode = "major",
                        (3, Value::Bytes(camelot)) => {
                            for (field, value) in fields(&camelot).unwrap_or_default() {
                                if let (1, Value::Bytes(bytes)) = (field, value) {
                                    tempo.camelot = text(bytes);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if !name.is_empty() && !mode.is_empty() {
                    tempo.key = format!("{name} {mode}");
                }
            }
            _ => {}
        }
    }
    (20.0..400.0).contains(&tempo.bpm).then_some(tempo)
}

impl Client {
    /// What Spotify knows about up to [`Client::DETAILS`] tracks. The others
    /// are missing.
    pub async fn tempos(&self, uris: &[String]) -> Result<HashMap<String, Tempo>> {
        let request = BatchedEntityRequest {
            entity_request: uris
                .iter()
                .take(BATCH)
                .map(|uri| EntityRequest {
                    entity_uri: uri.clone(),
                    query: vec![ExtensionQuery {
                        extension_kind: EnumOrUnknown::<ExtensionKind>::from_i32(KIND),
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        if request.entity_request.is_empty() {
            return Ok(HashMap::new());
        }
        let session = self.session();
        let answer = session.spclient().get_extended_metadata(request).await?;
        Ok(answer
            .extended_metadata
            .into_iter()
            .flat_map(|array| array.extension_data)
            .filter_map(|mut item| {
                let tempo = parse(&item.extension_data.take()?.value)?;
                Some((item.entity_uri, tempo))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(field: u8, bytes: &[u8]) -> Vec<u8> {
        [&[field << 3 | 2, bytes.len() as u8], bytes].concat()
    }

    #[test]
    fn reads_tempo_and_key() {
        let mut bytes = vec![1 << 3 | 1];
        bytes.extend(70.5f64.to_le_bytes());
        let key = [
            message(1, b"D#"),
            vec![2 << 3, 2],
            message(3, &message(1, b"5B")),
        ];
        bytes.extend(message(2, &key.concat()));
        // Something new does not hurt.
        bytes.extend(message(9, b"new"));
        let tempo = parse(&bytes).unwrap();
        assert_eq!(tempo.bpm, 70.5);
        assert_eq!(
            (tempo.key.as_str(), tempo.camelot.as_str()),
            ("D# major", "5B")
        );
    }

    #[test]
    fn leaves_out_what_makes_no_sense() {
        assert_eq!(parse(b""), None);
        assert_eq!(parse(b"\xff\xff\xff"), None);
        let mut bytes = vec![1 << 3 | 1];
        bytes.extend(f64::NAN.to_le_bytes());
        assert_eq!(parse(&bytes), None);
    }
}
