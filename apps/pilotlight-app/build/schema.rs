//! Extracts the settings schema from `crates/core/src/config.rs`: structs with their
//! fields, types and doc comments (German, then English after `en:`), and the
//! `choice!` enums with their TOML names. The choices' labels come from the real
//! enums at run time (`pilotlight_core::config::choice_options`).
//!
//! The settings page is generated from this, so a field added to the config shows up
//! in the app without touching the app; the doc comment becomes its label and help.
//! Shared by `build.rs` and the crate's tests (which check it against the real types).

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Doc {
    pub de: String,
    pub en: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub ty: String,
    pub doc: Doc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Struct {
    pub name: String,
    pub doc: Doc,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub name: String,
    /// TOML names in declaration order.
    pub values: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Schema {
    pub structs: Vec<Struct>,
    pub choices: Vec<Choice>,
}

enum State {
    Top,
    InStruct(Struct),
    ChoiceHead,
    ChoiceBody(Choice),
}

/// Line-based on purpose: `config.rs` follows a fixed shape (one field per line,
/// `choice!` blocks with one variant per line), and anything unexpected is skipped
/// instead of failing the build.
pub fn parse(src: &str) -> Schema {
    let mut schema = Schema::default();
    let mut docs: Vec<String> = Vec::new();
    let mut state = State::Top;

    for raw in src.lines() {
        let line = raw.trim();
        if let Some(doc) = line.strip_prefix("///") {
            docs.push(doc.trim().to_string());
            continue;
        }
        if line.starts_with("#[") {
            continue;
        }
        let doc = split_languages(&docs);
        let had_docs = !docs.is_empty();
        docs.clear();

        state = match state {
            State::Top => {
                if let Some(name) = struct_start(line) {
                    State::InStruct(Struct {
                        name,
                        doc,
                        fields: Vec::new(),
                    })
                } else if line == "choice!(" {
                    State::ChoiceHead
                } else {
                    State::Top
                }
            }
            State::InStruct(mut s) => {
                if line.starts_with('}') {
                    schema.structs.push(s);
                    State::Top
                } else {
                    if let Some((name, ty)) = field(line) {
                        s.fields.push(Field {
                            name,
                            ty,
                            doc: if had_docs { doc } else { Doc::default() },
                        });
                    }
                    State::InStruct(s)
                }
            }
            State::ChoiceHead => match line.strip_suffix('{').map(str::trim) {
                Some(name) if is_ident(name) => State::ChoiceBody(Choice {
                    name: name.to_string(),
                    values: Vec::new(),
                }),
                _ if line.starts_with(')') => State::Top,
                _ => State::ChoiceHead,
            },
            State::ChoiceBody(mut c) => {
                if line.starts_with('}') {
                    schema.choices.push(c);
                    State::Top
                } else {
                    if let Some(value) = variant(line) {
                        c.values.push(value);
                    }
                    State::ChoiceBody(c)
                }
            }
        };
    }
    schema
}

/// German lines up to the first one starting with `en:`, English from there.
fn split_languages(docs: &[String]) -> Doc {
    let at = docs.iter().position(|d| d.starts_with("en:"));
    let (de, en) = match at {
        Some(i) => (&docs[..i], &docs[i..]),
        None => (docs, &[][..]),
    };
    let mut en: Vec<String> = en.to_vec();
    if let Some(first) = en.first_mut() {
        *first = first["en:".len()..].trim().to_string();
    }
    Doc {
        de: join_docs(de),
        en: join_docs(&en),
    }
}

fn join_docs(docs: &[String]) -> String {
    docs.iter()
        .map(|d| d.as_str())
        .filter(|d| !d.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !s.starts_with(|c: char| c.is_ascii_digit())
}

/// `pub struct Name {` -> `Name`.
fn struct_start(line: &str) -> Option<String> {
    let rest = line.strip_prefix("pub struct ")?;
    let name = rest.strip_suffix('{')?.trim();
    is_ident(name).then(|| name.to_string())
}

/// `pub name: Type,` -> `(name, Type)`.
fn field(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("pub ")?.strip_suffix(',')?;
    let (name, ty) = rest.split_once(':')?;
    let (name, ty) = (name.trim(), ty.trim());
    (is_ident(name) && !ty.is_empty()).then(|| (name.to_string(), ty.to_string()))
}

/// `Variant = "toml" / label,` -> `toml`. The label may span lines; only the
/// line with the variant name counts.
fn variant(line: &str) -> Option<String> {
    let (name, rest) = line.split_once('=')?;
    if !is_ident(name.trim()) {
        return None;
    }
    let toml = rest.trim().strip_prefix('"')?.split('"').next()?;
    Some(toml.to_string())
}

/// Rust source defining `STRUCTS` and `CHOICES` with the types of `settings::schema`.
pub fn to_rust(schema: &Schema) -> String {
    let mut out = String::from("// Generated by build.rs from crates/core/src/config.rs.\n\n");
    out.push_str("pub static STRUCTS: &[StructDef] = &[\n");
    for s in &schema.structs {
        out.push_str(&format!(
            "    StructDef {{ name: {:?}, doc: Text::new({:?}, {:?}), fields: &[\n",
            s.name, s.doc.de, s.doc.en
        ));
        for f in &s.fields {
            out.push_str(&format!(
                "        FieldDef {{ name: {:?}, ty: {:?}, doc: Text::new({:?}, {:?}) }},\n",
                f.name, f.ty, f.doc.de, f.doc.en
            ));
        }
        out.push_str("    ] },\n");
    }
    out.push_str("];\n\npub static CHOICES: &[ChoiceDef] = &[\n");
    for c in &schema.choices {
        out.push_str(&format!("    ChoiceDef {{ name: {:?}, values: &[", c.name));
        for value in &c.values {
            out.push_str(&format!("{value:?}, "));
        }
        out.push_str("] },\n");
    }
    out.push_str("];\n");
    out
}
