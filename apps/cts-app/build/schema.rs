//! Extracts the settings schema from `crates/core/src/config.rs`: structs with their
//! fields, types and German doc comments, and the `choice!` enums with their TOML
//! names and labels.
//!
//! The settings page is generated from this, so a field added to the config shows up
//! in the app without touching the app; the doc comment becomes its label and help.
//! Shared by `build.rs` and the crate's tests (which check it against the real types).

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub ty: String,
    pub doc: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Struct {
    pub name: String,
    pub doc: String,
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub name: String,
    pub doc: String,
    /// `(toml, label)` in declaration order.
    pub options: Vec<(String, String)>,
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
        let doc = join_docs(&docs);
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
                            doc: if had_docs { doc } else { String::new() },
                        });
                    }
                    State::InStruct(s)
                }
            }
            State::ChoiceHead => match line.strip_suffix('{').map(str::trim) {
                Some(name) if is_ident(name) => State::ChoiceBody(Choice {
                    name: name.to_string(),
                    doc,
                    options: Vec::new(),
                }),
                _ if line.starts_with(')') => State::Top,
                _ => State::ChoiceHead,
            },
            State::ChoiceBody(mut c) => {
                if line.starts_with('}') {
                    schema.choices.push(c);
                    State::Top
                } else {
                    if let Some(option) = variant(line) {
                        c.options.push(option);
                    }
                    State::ChoiceBody(c)
                }
            }
        };
    }
    schema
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

/// `Variant = "toml" / "Label",` -> `(toml, Label)`.
fn variant(line: &str) -> Option<(String, String)> {
    let (_, rest) = line.split_once('=')?;
    let mut quoted = rest.split('"').skip(1).step_by(2);
    let toml = quoted.next()?;
    let label = quoted.next()?;
    Some((toml.to_string(), label.to_string()))
}

/// Rust source defining `STRUCTS` and `CHOICES` with the types of `settings::schema`.
pub fn to_rust(schema: &Schema) -> String {
    let mut out = String::from("// Generated by build.rs from crates/core/src/config.rs.\n\n");
    out.push_str("pub static STRUCTS: &[StructDef] = &[\n");
    for s in &schema.structs {
        out.push_str(&format!(
            "    StructDef {{ name: {:?}, doc: {:?}, fields: &[\n",
            s.name, s.doc
        ));
        for f in &s.fields {
            out.push_str(&format!(
                "        FieldDef {{ name: {:?}, ty: {:?}, doc: {:?} }},\n",
                f.name, f.ty, f.doc
            ));
        }
        out.push_str("    ] },\n");
    }
    out.push_str("];\n\npub static CHOICES: &[ChoiceDef] = &[\n");
    for c in &schema.choices {
        out.push_str(&format!(
            "    ChoiceDef {{ name: {:?}, doc: {:?}, options: &[",
            c.name, c.doc
        ));
        for (toml, label) in &c.options {
            out.push_str(&format!("({toml:?}, {label:?}), "));
        }
        out.push_str("] },\n");
    }
    out.push_str("];\n");
    out
}
