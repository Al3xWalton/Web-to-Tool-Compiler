//! Serde helpers for the quirks of XML-style JSON, which some apps send: a
//! list field that is one object, an array, or `""` when empty; and `""`
//! standing for null. Use them with `#[serde(default, deserialize_with = "...")]`
//! only when a real read shows the shape (`method/build.md`).

use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer};

/// A list field that may arrive as one object, an array, `""` or null: always a `Vec<T>`.
///
/// ```ignore
/// #[serde(default, deserialize_with = "crate::json::one_or_many")]
/// rooms: Vec<Room>,
/// ```
///
/// # Errors
/// If the value is a string other than `""`, or an item does not decode.
pub fn one_or_many<'de, D, T>(de: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    use serde::de::Error;
    match serde_json::Value::deserialize(de)? {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::String(s) if s.is_empty() => Ok(Vec::new()),
        serde_json::Value::Array(items) => items
            .into_iter()
            .map(|v| serde_json::from_value(v).map_err(D::Error::custom))
            .collect(),
        one => serde_json::from_value(one)
            .map(|item| vec![item])
            .map_err(D::Error::custom),
    }
}

/// A field where `""` stands for null: `""` and null are `None`, any other
/// value is `Some`.
///
/// ```ignore
/// #[serde(default, deserialize_with = "crate::json::empty_as_none")]
/// end: Option<String>,
/// ```
///
/// # Errors
/// If the value does not decode as `T`.
pub fn empty_as_none<'de, D, T>(de: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Option::<serde_json::Value>::deserialize(de)?;
    match value {
        None => Ok(None),
        Some(serde_json::Value::String(s)) if s.is_empty() => Ok(None),
        Some(v) => serde_json::from_value(v)
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Room {
        name: String,
    }

    #[derive(Debug, Deserialize)]
    struct Event {
        #[serde(default, deserialize_with = "super::one_or_many")]
        rooms: Vec<Room>,
        #[serde(default, deserialize_with = "super::empty_as_none")]
        end: Option<String>,
        #[serde(default, deserialize_with = "super::empty_as_none")]
        seats: Option<u32>,
    }

    fn event(json: &str) -> Event {
        serde_json::from_str(json).expect("decodes")
    }

    #[test]
    fn a_list_may_be_an_object_an_array_or_empty() {
        let one = event(r#"{"rooms":{"name":"A"}}"#);
        assert_eq!(one.rooms, [Room { name: "A".into() }]);
        let many = event(r#"{"rooms":[{"name":"A"},{"name":"B"}]}"#);
        assert_eq!(many.rooms.len(), 2);
        for empty in [
            r#"{"rooms":""}"#,
            r#"{"rooms":null}"#,
            r#"{"rooms":[]}"#,
            "{}",
        ] {
            assert!(event(empty).rooms.is_empty(), "{empty}");
        }
    }

    #[test]
    fn a_list_field_of_the_wrong_shape_is_an_error() {
        for bad in [r#"{"rooms":"text"}"#, r#"{"rooms":7}"#, r#"{"rooms":[7]}"#] {
            assert!(serde_json::from_str::<Event>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_empty_string_is_none() {
        let e = event(r#"{"end":"","seats":""}"#);
        assert_eq!((e.end, e.seats), (None, None));
        let e = event(r#"{"end":null}"#);
        assert_eq!(e.end, None);
        let e = event(r#"{"end":"10:30","seats":12}"#);
        assert_eq!((e.end.as_deref(), e.seats), (Some("10:30"), Some(12)));
        assert!(serde_json::from_str::<Event>(r#"{"seats":"x"}"#).is_err());
    }

    /// Blank rows (`{}` or `""`) in a list: a fixture like this catches a row
    /// that fails to decode and so drops the whole list.
    #[test]
    fn blank_rows_decode_when_their_fields_default() {
        #[derive(Debug, Deserialize)]
        struct Day {
            #[serde(default, deserialize_with = "super::one_or_many")]
            events: Vec<Event>,
        }
        let day: Day =
            serde_json::from_str(r#"{"events":[{"rooms":{"name":"A"}},{}]}"#).expect("ok");
        assert_eq!(day.events.len(), 2);
        assert!(day.events[1].rooms.is_empty());
    }
}
