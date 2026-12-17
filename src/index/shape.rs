//! JSON layouts: what a response looks like, never what it holds.
//!
//! `Shape::of` reduces a value to its keys and types in memory. A string's
//! content is dropped, and so are the keys of any object whose keys could be
//! data (ids, emails, tokens, names) becomes a [`Shape::Map`], which stores
//! only the shape of its values. An object is a map when a key has a character
//! no field name needs (`.`, `-`, `@`, a space), when it has more than
//! [`MAX_KEYS`] keys, or when it has three or more keys that all hold one
//! similar object or array shape (a dictionary keyed by names).

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

/// Levels of nesting read before the rest is called unknown.
const MAX_DEPTH: usize = 12;
/// Array elements (and map values) merged into one shape.
const MAX_SAMPLES: usize = 50;
/// More keys than this and an object is treated as a map.
const MAX_KEYS: usize = 300;

/// A JSON layout.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Shape {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool,
    /// A number; `integer` is false once any sample was not whole.
    Number {
        /// Whether every sample was an integer.
        integer: bool,
    },
    /// A string. Its content is never kept.
    String {
        /// `date-time` when every sample looked like RFC 3339.
        #[serde(skip_serializing_if = "Option::is_none")]
        format: Option<String>,
    },
    /// A list, all elements merged into one shape.
    Array {
        /// The shape of the elements; unknown for an empty list.
        items: Box<Shape>,
    },
    /// An object with fixed, safe-to-keep keys.
    Object {
        /// The keys and their shapes.
        fields: BTreeMap<String, Field>,
    },
    /// An object whose keys are data (ids, emails): the keys are dropped.
    Map {
        /// The merged shape of the values.
        values: Box<Shape>,
    },
    /// More than one kind of value seen. Flattened, deduplicated, sorted, and
    /// with at most one variant of each kind.
    Union {
        /// The variants.
        variants: Vec<Shape>,
    },
    /// Nothing was seen to say (an empty list, or deeper than the depth cap).
    Unknown,
}

/// One key of an object.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Field {
    /// The value's shape.
    pub shape: Shape,
    /// True when some samples had no such key.
    #[serde(skip_serializing_if = "is_false")]
    pub optional: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Shape {
    /// The layout of one JSON value.
    pub fn of(value: &Value) -> Shape {
        of_at(value, 0)
    }

    /// The layout as one line of TypeScript-like text, cut at `cap`
    /// characters with `…`.
    pub fn compact(&self, cap: usize) -> String {
        let mut out = String::new();
        self.write_compact(&mut out, cap);
        if out.chars().count() > cap {
            out = out.chars().take(cap).collect();
            out.push('…');
        }
        out
    }

    fn write_compact(&self, out: &mut String, cap: usize) {
        // Stop early: the caller cuts at `cap` anyway.
        if out.len() > cap.saturating_mul(4) {
            return;
        }
        match self {
            Shape::Null => out.push_str("null"),
            Shape::Bool => out.push_str("boolean"),
            Shape::Number { .. } => out.push_str("number"),
            Shape::String { format: None } => out.push_str("string"),
            Shape::String { format: Some(f) } => {
                out.push_str("string(");
                out.push_str(f);
                out.push(')');
            }
            Shape::Array { items } => {
                if matches!(**items, Shape::Union { .. }) {
                    out.push('(');
                    items.write_compact(out, cap);
                    out.push(')');
                } else {
                    items.write_compact(out, cap);
                }
                out.push_str("[]");
            }
            Shape::Object { fields } => {
                out.push('{');
                for (i, (k, f)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    if k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                        out.push_str(k);
                    } else {
                        out.push('"');
                        out.push_str(k);
                        out.push('"');
                    }
                    if f.optional {
                        out.push('?');
                    }
                    out.push_str(": ");
                    f.shape.write_compact(out, cap);
                }
                out.push('}');
            }
            Shape::Map { values } => {
                out.push_str("{[key: string]: ");
                values.write_compact(out, cap);
                out.push('}');
            }
            Shape::Union { variants } => {
                // `null` goes last, as people write it.
                let mut first = true;
                for v in variants.iter().filter(|v| **v != Shape::Null) {
                    if !first {
                        out.push_str(" | ");
                    }
                    first = false;
                    v.write_compact(out, cap);
                }
                if variants.contains(&Shape::Null) {
                    if !first {
                        out.push_str(" | ");
                    }
                    out.push_str("null");
                }
            }
            Shape::Unknown => out.push_str("unknown"),
        }
    }

    /// The fields of an object shape, or of the object variant of a union
    /// such as `{...} | null`.
    pub fn object_fields(&self) -> Option<&BTreeMap<String, Field>> {
        match self {
            Shape::Object { fields } => Some(fields),
            Shape::Union { variants } => variants.iter().find_map(Shape::object_fields),
            _ => None,
        }
    }
}

fn of_at(value: &Value, depth: usize) -> Shape {
    if depth >= MAX_DEPTH {
        return Shape::Unknown;
    }
    match value {
        Value::Null => Shape::Null,
        Value::Bool(_) => Shape::Bool,
        Value::Number(n) => Shape::Number {
            integer: n.is_i64() || n.is_u64(),
        },
        Value::String(s) => Shape::String {
            format: looks_like_datetime(s).then(|| "date-time".to_string()),
        },
        Value::Array(items) => Shape::Array {
            items: Box::new(
                items
                    .iter()
                    .take(MAX_SAMPLES)
                    .map(|v| of_at(v, depth + 1))
                    .reduce(|a, b| merge(&a, &b))
                    .unwrap_or(Shape::Unknown),
            ),
        },
        Value::Object(map) => {
            let shapes: Vec<(&String, Shape)> = if map.len() <= MAX_KEYS {
                map.iter().map(|(k, v)| (k, of_at(v, depth + 1))).collect()
            } else {
                Vec::new()
            };
            let as_object = map.len() <= MAX_KEYS
                && map.keys().all(|k| key_is_safe(k))
                && !is_dictionary(&shapes.iter().map(|(_, s)| s).collect::<Vec<_>>());
            if as_object {
                Shape::Object {
                    fields: shapes
                        .into_iter()
                        .map(|(k, shape)| {
                            (
                                k.clone(),
                                Field {
                                    shape,
                                    optional: false,
                                },
                            )
                        })
                        .collect(),
                }
            } else {
                // The children are read once: reuse them when they were.
                let values = if shapes.is_empty() {
                    map.values()
                        .take(MAX_SAMPLES)
                        .map(|v| of_at(v, depth + 1))
                        .reduce(|a, b| merge(&a, &b))
                } else {
                    shapes
                        .into_iter()
                        .take(MAX_SAMPLES)
                        .map(|(_, s)| s)
                        .reduce(|a, b| merge(&a, &b))
                };
                Shape::Map {
                    values: Box::new(values.unwrap_or(Shape::Unknown)),
                }
            }
        }
    }
}

/// Whether all of an object's keys are data rather than field names: 20 or
/// more keys, or values that look like the entries of a dictionary. (A single
/// key that is not a plain field name is handled by [`key_is_safe`].) Such
/// keys must never be written in a path.
pub(super) fn keys_are_data(map: &serde_json::Map<String, Value>) -> bool {
    if map.len() >= 20 {
        return true;
    }
    if map.len() < 3 {
        return false;
    }
    let shapes: Vec<Shape> = map.values().map(Shape::of).collect();
    is_dictionary(&shapes.iter().collect::<Vec<_>>())
}

/// Whether the values of an object look like the entries of a dictionary
/// keyed by data: three or more values that are all objects of mostly the
/// same keys, or all arrays of one merged element shape. A record, whose
/// values are mixed scalars and differently shaped objects, is not.
fn is_dictionary(values: &[&Shape]) -> bool {
    if values.len() < 3 {
        return false;
    }
    if values
        .iter()
        .all(|v| matches!(v, Shape::Object { .. } | Shape::Map { .. }))
    {
        let all_keys: std::collections::BTreeSet<&String> = values
            .iter()
            .filter_map(|v| match v {
                Shape::Object { fields } => Some(fields.keys()),
                _ => None,
            })
            .flatten()
            .collect();
        // Each object must hold at least two thirds of all the keys seen.
        return values.iter().all(|v| match v {
            Shape::Object { fields } => fields.len() * 3 >= all_keys.len() * 2,
            _ => true,
        });
    }
    if values.iter().all(|v| matches!(v, Shape::Array { .. })) {
        let merged = values
            .iter()
            .filter_map(|v| match v {
                Shape::Array { items } => Some((**items).clone()),
                _ => None,
            })
            .reduce(|a, b| merge(&a, &b));
        return merged.is_some_and(|m| !matches!(m, Shape::Union { .. } | Shape::Unknown));
    }
    false
}

/// `^[A-Za-z_][A-Za-z0-9_]{0,63}$`, not all digits, not a UUID and at most 2
/// digits, so a key that is an id or a token in disguise is more likely to be
/// caught. `.` and `-` are not allowed: `jane.doe` and `acme-corp` are names,
/// where a field name is `snake_case` or `camelCase`.
pub(super) fn key_is_safe(k: &str) -> bool {
    let b = k.as_bytes();
    (1..=64).contains(&b.len())
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
        && !b.iter().all(u8::is_ascii_digit)
        && b.iter().filter(|c| c.is_ascii_digit()).count() <= 2
        && !super::pattern::is_uuid(k)
}

/// RFC 3339: `YYYY-MM-DDTHH:MM:SS[.f+](Z|±HH:MM)`. Only the shape is checked.
fn looks_like_datetime(s: &str) -> bool {
    let b = s.as_bytes();
    let d = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    if b.len() < 20
        || !(0..4).all(d)
        || !at(4, b'-')
        || !(5..7).all(d)
        || !at(7, b'-')
        || !(8..10).all(d)
        || !(at(10, b'T') || at(10, b't'))
        || !(11..13).all(d)
        || !at(13, b':')
        || !(14..16).all(d)
        || !at(16, b':')
        || !(17..19).all(d)
    {
        return false;
    }
    let mut i = 19;
    if at(i, b'.') {
        i += 1;
        let start = i;
        while d(i) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    match b.get(i) {
        Some(b'Z' | b'z') => i + 1 == b.len(),
        Some(b'+' | b'-') => {
            i + 6 == b.len() && d(i + 1) && d(i + 2) && at(i + 3, b':') && d(i + 4) && d(i + 5)
        }
        _ => false,
    }
}

/// Which slot a shape takes in a union. Objects and maps share one.
fn kind(s: &Shape) -> u8 {
    match s {
        Shape::Null => 0,
        Shape::Bool => 1,
        Shape::Number { .. } => 2,
        Shape::String { .. } => 3,
        Shape::Array { .. } => 4,
        Shape::Object { .. } | Shape::Map { .. } => 5,
        Shape::Union { .. } | Shape::Unknown => 6,
    }
}

/// Flatten, drop unknowns, merge variants of one kind, dedupe and sort.
fn normalize(parts: Vec<Shape>) -> Shape {
    let mut flat = Vec::new();
    let mut stack = parts;
    while let Some(p) = stack.pop() {
        match p {
            Shape::Union { variants } => stack.extend(variants),
            Shape::Unknown => {}
            other => flat.push(other),
        }
    }
    let mut slots: Vec<Shape> = Vec::new();
    for v in flat {
        match slots.iter_mut().find(|s| kind(s) == kind(&v)) {
            Some(s) => *s = merge(s, &v),
            None => slots.push(v),
        }
    }
    slots.sort();
    slots.dedup();
    match slots.len() {
        0 => Shape::Unknown,
        1 => slots.swap_remove(0),
        _ => Shape::Union { variants: slots },
    }
}

/// Combine the shapes of two samples of the same thing. A key missing on one
/// side becomes optional; `null` plus X becomes a union; an object and a map
/// become a map, and so do two objects that together hold more than
/// [`MAX_KEYS`] keys.
pub fn merge(a: &Shape, b: &Shape) -> Shape {
    match (a, b) {
        (Shape::Unknown, x) | (x, Shape::Unknown) => x.clone(),
        (x, y) if x == y => x.clone(),
        (Shape::Union { .. }, _) | (_, Shape::Union { .. }) => {
            normalize(vec![a.clone(), b.clone()])
        }
        (Shape::Number { integer: i }, Shape::Number { integer: j }) => {
            Shape::Number { integer: *i && *j }
        }
        (Shape::String { format: f }, Shape::String { format: g }) => Shape::String {
            format: if f == g { f.clone() } else { None },
        },
        (Shape::Array { items: x }, Shape::Array { items: y }) => Shape::Array {
            items: Box::new(merge(x, y)),
        },
        (Shape::Map { values: x }, Shape::Map { values: y }) => Shape::Map {
            values: Box::new(merge(x, y)),
        },
        (Shape::Object { fields: x }, Shape::Object { fields: y }) => {
            let mut out = BTreeMap::new();
            for (k, fx) in x {
                let field = match y.get(k) {
                    Some(fy) => Field {
                        shape: merge(&fx.shape, &fy.shape),
                        optional: fx.optional || fy.optional,
                    },
                    None => Field {
                        shape: fx.shape.clone(),
                        optional: true,
                    },
                };
                out.insert(k.clone(), field);
            }
            for (k, fy) in y {
                if !x.contains_key(k) {
                    out.insert(
                        k.clone(),
                        Field {
                            shape: fy.shape.clone(),
                            optional: true,
                        },
                    );
                }
            }
            if out.len() > MAX_KEYS {
                // Two samples of one thing that together hold this many keys
                // are a dictionary seen in pieces.
                return Shape::Map {
                    values: Box::new(
                        out.values()
                            .take(MAX_SAMPLES)
                            .fold(Shape::Unknown, |acc, f| merge(&acc, &f.shape)),
                    ),
                };
            }
            Shape::Object { fields: out }
        }
        (Shape::Object { fields }, Shape::Map { values })
        | (Shape::Map { values }, Shape::Object { fields }) => {
            let all = fields
                .values()
                .fold((**values).clone(), |acc, f| merge(&acc, &f.shape));
            Shape::Map {
                values: Box::new(all),
            }
        }
        _ => normalize(vec![a.clone(), b.clone()]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn s(v: Value) -> Shape {
        Shape::of(&v)
    }

    fn obj(v: &Shape) -> &BTreeMap<String, Field> {
        match v {
            Shape::Object { fields } => fields,
            other => panic!("expected an object, got {other:?}"),
        }
    }

    #[test]
    fn scalars() {
        assert_eq!(s(json!(null)), Shape::Null);
        assert_eq!(s(json!(true)), Shape::Bool);
        assert_eq!(s(json!(3)), Shape::Number { integer: true });
        assert_eq!(s(json!(3.5)), Shape::Number { integer: false });
        assert_eq!(s(json!("hi")), Shape::String { format: None });
    }

    #[test]
    fn date_time_hint() {
        for ok in [
            "2024-05-01T10:20:30Z",
            "2024-05-01T10:20:30.123+01:00",
            "2024-05-01t10:20:30-05:30",
        ] {
            assert!(looks_like_datetime(ok), "{ok}");
            assert_eq!(
                s(json!(ok)),
                Shape::String {
                    format: Some("date-time".into())
                }
            );
        }
        for bad in [
            "2024-05-01",
            "2024-05-01T10:20:30",
            "2024-05-01T10:20:30.Z",
            "2024-05-01T10:20:30+0100",
            "hello world, this is text",
            "",
        ] {
            assert!(!looks_like_datetime(bad), "{bad}");
        }
    }

    #[test]
    fn arrays_merge_elements_and_mark_optional() {
        let shape = s(
            json!([{"id": 1, "name": "a", "term": null}, {"id": 2, "name": "b", "term": {"id": 5}}, {"id": 3}]),
        );
        let Shape::Array { items } = &shape else {
            panic!("expected an array");
        };
        let f = obj(items);
        assert!(!f["id"].optional);
        assert!(f["name"].optional);
        assert!(f["term"].optional);
        assert!(matches!(f["term"].shape, Shape::Union { .. }));
    }

    #[test]
    fn empty_array_is_unknown_items() {
        assert_eq!(
            s(json!([])),
            Shape::Array {
                items: Box::new(Shape::Unknown)
            }
        );
        assert_eq!(s(json!([])).compact(100), "unknown[]");
    }

    #[test]
    fn arrays_read_only_the_first_fifty() {
        let mut items: Vec<Value> = (0..50).map(|_| json!({"a": 1})).collect();
        items.push(json!({"b": "zzz"}));
        let Shape::Array { items } = s(Value::Array(items)) else {
            panic!("expected an array");
        };
        assert!(!obj(&items).contains_key("b"));
    }

    #[test]
    fn depth_is_capped_at_twelve_levels() {
        let mut v = json!(1);
        for _ in 0..20 {
            v = json!({ "a": v });
        }
        let mut shape = &s(v);
        let mut levels = 0;
        while let Shape::Object { fields } = shape {
            levels += 1;
            shape = &fields["a"].shape;
        }
        assert_eq!(levels, 12);
        assert_eq!(*shape, Shape::Unknown);
    }

    #[test]
    fn data_keys_make_a_map_and_the_keys_are_dropped() {
        let by_email = s(
            json!({"zq@example.invalid": {"name": "x"}, "other@example.invalid": {"name": "y", "age": 3}}),
        );
        let Shape::Map { values } = &by_email else {
            panic!("expected a map, got {by_email:?}");
        };
        assert!(obj(values)["age"].optional);
        assert!(
            !serde_json::to_string(&by_email)
                .expect("serializes")
                .contains("example")
        );
        assert!(matches!(s(json!({"123": 1})), Shape::Map { .. }));
        assert!(matches!(s(json!({"id": 1, "7": 2})), Shape::Map { .. }));
        assert!(matches!(s(json!({"a b": 1})), Shape::Map { .. }));
        assert!(matches!(
            s(json!({"123e4567-e89b-12d3-a456-426614174000": 1})),
            Shape::Map { .. }
        ));
        assert!(matches!(s(json!({"a1b2c3": 1})), Shape::Map { .. }));
        assert!(matches!(
            s(json!({"display_name": 1, "camelCase": 2, "_a": 3})),
            Shape::Object { .. }
        ));
        for key in ["x.y", "x-y", "a@b", "a b", "jane.doe", "acme-corp"] {
            assert!(
                matches!(s(json!({ key: 1 })), Shape::Map { .. }),
                "{key} should make a map"
            );
        }
        assert!(matches!(s(json!({"a".repeat(65): 1})), Shape::Map { .. }));
    }

    #[test]
    fn too_many_keys_make_a_map() {
        let unique: serde_json::Map<String, Value> = (0..301u32)
            .map(|i| {
                let name: String =
                    std::iter::successors(Some(i), |n| (*n >= 26).then(|| n / 26 - 1))
                        .map(|n| char::from(b'a' + u8::try_from(n % 26).expect("under 26")))
                        .collect();
                (name, json!(1))
            })
            .collect();
        assert_eq!(unique.len(), 301);
        assert!(matches!(
            Shape::of(&Value::Object(unique)),
            Shape::Map { .. }
        ));
        let at_limit: serde_json::Map<String, Value> = (0..300u32)
            .map(|i| {
                let name: String =
                    std::iter::successors(Some(i), |n| (*n >= 26).then(|| n / 26 - 1))
                        .map(|n| char::from(b'a' + u8::try_from(n % 26).expect("under 26")))
                        .collect();
                (name, json!(1))
            })
            .collect();
        assert!(matches!(
            Shape::of(&Value::Object(at_limit)),
            Shape::Object { .. }
        ));
    }

    #[test]
    fn merge_rules() {
        let int = Shape::Number { integer: true };
        let num = Shape::Number { integer: false };
        assert_eq!(merge(&int, &num), num);
        assert_eq!(merge(&Shape::Unknown, &Shape::Bool), Shape::Bool);
        assert_eq!(
            merge(&Shape::Null, &Shape::Bool),
            Shape::Union {
                variants: vec![Shape::Null, Shape::Bool]
            }
        );
        let dt = Shape::String {
            format: Some("date-time".into()),
        };
        let plain = Shape::String { format: None };
        assert_eq!(merge(&dt, &plain), plain);
        assert_eq!(merge(&dt, &dt), dt);
        // Object and map: a map.
        let o = s(json!({"id": 1}));
        let m = s(json!({"a@b.c": {"x": 1}}));
        assert!(matches!(merge(&o, &m), Shape::Map { .. }));
        assert_eq!(merge(&o, &m), merge(&m, &o));
    }

    #[test]
    fn union_is_flattened_deduplicated_and_sorted() {
        let a = merge(&Shape::Null, &Shape::Bool);
        let b = merge(&Shape::Bool, &Shape::String { format: None });
        let u = merge(&a, &b);
        assert_eq!(
            u,
            Shape::Union {
                variants: vec![Shape::Null, Shape::Bool, Shape::String { format: None }]
            }
        );
        assert_eq!(merge(&b, &a), u);
        // Two object variants collapse into one.
        let two = merge(
            &merge(&s(json!({"a": 1})), &Shape::Null),
            &s(json!({"b": 1})),
        );
        let Shape::Union { variants } = &two else {
            panic!("expected a union");
        };
        assert_eq!(variants.len(), 2);
        assert!(obj(&variants[1])["a"].optional);
    }

    #[test]
    fn compact_form() {
        let shape = merge(
            &s(json!([{"id": 1, "name": "a", "term": {"id": 2, "name": "t"}}])),
            &s(json!([{"id": 1, "name": "a", "term": null}])),
        );
        assert_eq!(
            shape.compact(200),
            "{id: number, name: string, term: {id: number, name: string} | null}[]"
        );
        let opt = merge(
            &s(json!({"id": 1, "term": {"id": 1}})),
            &s(json!({"id": 2})),
        );
        assert_eq!(opt.compact(200), "{id: number, term?: {id: number}}");
        assert_eq!(s(json!([null, "x"])).compact(200), "(string | null)[]");
        assert_eq!(
            s(json!({"a@b.c": {"n": 1}})).compact(200),
            "{[key: string]: {n: number}}"
        );
        assert_eq!(s(json!({"x-y": 1})).compact(200), "{[key: string]: number}");
        assert_eq!(
            s(json!("2024-05-01T10:20:30Z")).compact(200),
            "string(date-time)"
        );
    }

    #[test]
    fn compact_is_cut_with_an_ellipsis() {
        let shape = s(json!({"alpha": 1, "beta": 2, "gamma": 3}));
        let cut = shape.compact(10);
        assert_eq!(cut.chars().count(), 11);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn serialized_shape_holds_no_values() {
        let shape = s(json!({"name": "Zelda Quixote", "n": 42, "tags": ["sk_live_ABC123xyz"]}));
        let text = serde_json::to_string(&shape).expect("serializes");
        for v in ["Zelda", "42", "sk_live"] {
            assert!(!text.contains(v), "{v} leaked into {text}");
        }
    }

    #[test]
    fn a_dictionary_keyed_by_names_is_a_map() {
        // The review's example, with ordinary-looking keys as well.
        let by_name = s(json!({
            "john_smith": {"role": "owner", "seen": 1},
            "jane.doe": {"role": "viewer", "seen": 2},
            "sam": {"role": "viewer", "seen": 3}
        }));
        let Shape::Map { values } = &by_name else {
            panic!("expected a map, got {by_name:?}");
        };
        assert_eq!(obj(values).len(), 2);
        let text = serde_json::to_string(&by_name).expect("serializes");
        for name in ["john", "smith", "jane", "doe", "sam"] {
            assert!(!text.contains(name), "{name} leaked: {text}");
        }
        // Three plain keys, each an array of one shape: also a dictionary.
        assert!(matches!(
            s(json!({"alice": [1, 2], "bob": [3], "carol": []})),
            Shape::Map { .. }
        ));
        // Two keys are too few to tell.
        assert!(matches!(
            s(json!({"alice": {"a": 1}, "bob": {"a": 2}})),
            Shape::Object { .. }
        ));
    }

    #[test]
    fn records_stay_objects() {
        // Mixed scalars and differently shaped objects: an ordinary record.
        let record = s(json!({
            "id": 1, "name": "x", "created_at": "2024-05-01T10:20:30Z",
            "term": {"id": 2, "name": "t"},
            "owner": {"id": 3, "email": "e", "avatar": {"url": "u"}},
            "settings": {"theme": "dark"},
            "tags": ["a"], "scores": [1, 2], "notes": [{"id": 1}]
        }));
        assert!(matches!(record, Shape::Object { .. }), "{record:?}");
        // Three arrays of different things are a record too.
        assert!(matches!(
            s(json!({"tags": ["a"], "scores": [1], "notes": [{"id": 1}]})),
            Shape::Object { .. }
        ));
        // About 60 fields of mixed types.
        let mut big = serde_json::Map::new();
        for i in 0..60 {
            let value = match i % 5 {
                0 => json!(i),
                1 => json!("text"),
                2 => json!(true),
                3 => json!({"id": i, "label": "x"}),
                _ => json!(null),
            };
            big.insert(
                format!(
                    "field_{}",
                    char::from(b'a' + u8::try_from(i % 26).expect("small"))
                ) + &"x".repeat(i / 26),
                value,
            );
        }
        assert_eq!(big.len(), 60);
        let shape = Shape::of(&Value::Object(big));
        assert!(matches!(shape, Shape::Object { .. }), "{shape:?}");
        // A response that is a list of records is an array of one object.
        assert!(matches!(
            s(json!([{"id": 1, "a": {"x": 1}}, {"id": 2, "a": {"x": 2}}])),
            Shape::Array { .. }
        ));
    }

    #[test]
    fn two_objects_that_together_hold_over_300_keys_merge_into_a_map() {
        let part = |range: std::ops::Range<u32>| {
            let fields: serde_json::Map<String, Value> = range
                .map(|i| {
                    let name: String =
                        std::iter::successors(Some(i), |n| (*n >= 26).then(|| n / 26 - 1))
                            .map(|n| char::from(b'a' + u8::try_from(n % 26).expect("under 26")))
                            .collect();
                    (name, json!(1))
                })
                .collect();
            Shape::of(&Value::Object(fields))
        };
        let a = part(0..200);
        let b = part(200..301);
        assert!(matches!(a, Shape::Object { .. }) && matches!(b, Shape::Object { .. }));
        assert!(matches!(merge(&a, &b), Shape::Map { .. }));
        // Within the cap they stay an object.
        assert!(matches!(
            merge(&part(0..100), &part(100..200)),
            Shape::Object { .. }
        ));
    }
}
