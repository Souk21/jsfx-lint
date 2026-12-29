use std::fs;
use std::fs::File;
use std::io::BufWriter;
use std::io::Write;
use std::path::Path;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
};
use std::{env, path::PathBuf};

use cfgrammar::yacc::YaccKind;
use lrlex::DefaultLexeme;
use lrpar::{CTParserBuilder, RecoveryKind};
use quote::{format_ident, quote};
use toml::Table;
use uuid::Uuid;

pub const MAX_TRACK_CHANNEL_COUNT: usize = 128;
pub const MAX_SLIDER_COUNT: usize = 256;
pub const SECTION_KINDS: [&str; 6] = ["init", "sample", "block", "slider", "serialize", "gfx"];
pub const SEVERITIES: [&str; 4] = ["silent", "style", "warning", "error"];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Not ideal, copy eel_pp to build target directory
    copy_eel_pp_to_output().expect("Could not copy eel_pp to output directory");
    generate_parser()?;

    let mut docs = generate_functions()?;
    docs.extend(generate_variables()?);
    generate_docs(&docs)?;
    generate_options()?;
    generate_snippets()?;
    generate_globals()?;
    generate_config()?;
    Ok(())
}

/// Names of the constants for the tokens that are not valid identifiers. The other ones have the same name as in the grammar.
const TOKEN_NAMES: [(&str, &str); 21] = [
    ("+", "PLUS"),
    ("-", "MINUS"),
    ("*", "STAR"),
    ("/", "SLASH"),
    ("%", "PERCENT"),
    ("^", "CARET"),
    ("&", "AMPERSAND"),
    ("|", "PIPE"),
    ("~", "TILDE"),
    ("!", "EXCLAMATION"),
    ("<", "LESS"),
    (">", "GREATER"),
    ("=", "EQUAL"),
    ("?", "QUESTION"),
    (":", "COLON"),
    (";", "SEMICOLON"),
    (",", "COMMA"),
    ("(", "LEFT_PAREN"),
    (")", "RIGHT_PAREN"),
    ("[", "LEFT_BRACKET"),
    ("]", "RIGHT_BRACKET"),
];

/// Generates the parser, and the ids of the tokens for `lexer.rs`
fn generate_parser() -> Result<(), Box<dyn Error>> {
    let parser = CTParserBuilder::<DefaultLexeme<u32>, u32>::new()
        .yacckind(YaccKind::Grmtools)
        // `section/diagnosis.rs` repairs the code
        .recoverer(RecoveryKind::None)
        .grammar_in_src_dir("../grammar/eel2.y")?
        .build()?;
    lrlex::ct_token_map(
        "token_ids",
        parser.token_map(),
        Some(&TOKEN_NAMES.into_iter().collect()),
    )
}

fn get_writer(file_name: &str) -> Result<BufWriter<File>, Box<dyn std::error::Error>> {
    let out_dir = env::var("OUT_DIR")?;
    let dest_path = Path::new(&out_dir).join(file_name);
    Ok(BufWriter::new(File::create(dest_path)?))
}

fn ascii_capitalize(s: &str) -> String {
    let mut str = s.to_string();
    if let Some(r) = str.get_mut(0..1) {
        r.make_ascii_uppercase();
    }
    str
}

fn snake_to_pascal_case(input: &str) -> String {
    let mut result = String::new();
    let mut capitalize_next = true;

    for c in input.chars() {
        if c == '_' {
            capitalize_next = true;
        } else if capitalize_next {
            result.push(c.to_ascii_uppercase());
            capitalize_next = false;
        } else {
            result.push(c);
        }
    }

    result
}

fn generate_config() -> Result<(), Box<dyn std::error::Error>> {
    let mut writer = get_writer("config.rs")?;
    let lints_path = env::current_dir()?.join("data/lints.toml");
    let table = fs::read_to_string(lints_path)?.parse::<Table>()?;
    let mut issue_kinds = vec![];
    // Use a BTreeMap to ensure a consistent ordering of the generated enum variants
    let mut severity_map = BTreeMap::new();
    let mut string_to_severity = Vec::new();
    let mut config_lines = Vec::new();
    let mut string_to_issue_kind = Vec::new();
    let mut issue_kind_names = Vec::new();
    let mut severities_enum = Vec::new();

    for severity in SEVERITIES {
        let severity_ident = format_ident!("{}", ascii_capitalize(severity));
        severities_enum.push(severity_ident.clone());
        string_to_severity.push(quote! {
            #severity => Some(Severity::#severity_ident)
        });
    }

    for (issue_kind, severity) in table.iter() {
        let Some(severity) = severity.as_str() else {
            return Err("Value is not a string".into());
        };
        if !SEVERITIES.contains(&severity) {
            return Err("Value is not a valid severity".into());
        }
        let severity_ident = format_ident!("{}", ascii_capitalize(severity));
        let issue_kind_ident = format_ident!("{}", snake_to_pascal_case(issue_kind));
        string_to_issue_kind.push(quote! {
            #issue_kind => Some(IssueKind::#issue_kind_ident)
        });
        issue_kind_names.push(quote! {
            Self::#issue_kind_ident => #issue_kind
        });
        issue_kinds.push(issue_kind_ident.clone());
        config_lines.push(quote! {
            config.insert(IssueKind::#issue_kind_ident, Severity::#severity_ident);
        });
        severity_map.insert(issue_kind_ident, severity_ident);
    }

    let config = quote! {
        #[derive(Debug, Eq, Hash, PartialEq, PartialOrd, Ord, Clone)]
        pub enum Severity {
            #(#severities_enum,)*
        }
        #[derive(Eq, Hash, PartialEq, Debug, Clone)]
        pub enum IssueKind {
            #(#issue_kinds,)*
        }
        impl IssueKind {
            /// Name in `data/lints.toml`, the settings and the flags, e.g. `my_lint`
            pub fn name(&self) -> &'static str {
                match self {
                    #(#issue_kind_names),*
                }
            }
        }
        pub fn get_default_config() -> HashMap<IssueKind, Severity> {
            let mut config = HashMap::new();
            #(#config_lines)*
            config
        }
        pub fn string_to_severity(s: &str) -> Option<Severity> {
            match s {
                #(#string_to_severity),*,
                _ => None,
            }
        }
        pub fn string_to_issue_kind(s: &str) -> Option<IssueKind> {
            match s {
                #(#string_to_issue_kind),*,
                _ => None,
            }
        }
    };

    writeln!(writer, "{}", config)?;
    Ok(())
}

/// The syntax is described at the top of `data/snippets.toml`
fn generate_snippets() -> Result<(), Box<dyn std::error::Error>> {
    let mut writer = get_writer("snippets.rs")?;
    let path = env::current_dir()?.join("data/snippets.toml");
    let table = fs::read_to_string(path)?.parse::<Table>()?;
    let mut snippets = Vec::new();
    for (name, snippet) in &table {
        let text = |key: &str| {
            let value = snippet.get(key).and_then(|value| value.as_str());
            value.ok_or(format!("Snippet '{name}' has no `{key}`"))
        };
        let (description, body) = (text("description")?, text("body")?);
        let contexts = match snippet.get("contexts") {
            Some(contexts) => contexts
                .as_array()
                .ok_or(format!("`contexts` of snippet '{name}' is not an array"))?
                .as_slice(),
            None => &[],
        };
        let contexts = contexts
            .iter()
            .map(|context| {
                context
                    .as_str()
                    .filter(|context| SECTION_KINDS.contains(context) || *context == "metadata")
                    .ok_or(format!("Unknown context {context} in snippet '{name}'"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        snippets.push(quote! { (#name, #description, #body, &[#(#contexts),*]) });
    }
    let snippets = quote! {
        /// Name, description, body and contexts
        pub(crate) const SNIPPETS: &[(&str, &str, &str, &[&str])] = &[#(#snippets),*];
    };
    writeln!(writer, "{}", snippets)?;
    Ok(())
}

fn generate_globals() -> Result<(), Box<dyn std::error::Error>> {
    let mut writer = get_writer("globals.rs")?;
    let section_kinds = SECTION_KINDS;
    let globals = quote! {
        pub const MAX_TRACK_CHANNEL_COUNT: usize = #MAX_TRACK_CHANNEL_COUNT;
        pub const MAX_SLIDER_COUNT: usize = #MAX_SLIDER_COUNT;
        pub const SECTION_KINDS: [&str; 6] = [#(#section_kinds),*];
    };
    write!(writer, "{}", globals)?;
    Ok(())
}

/// Parses comma separated contexts from `data/`, e.g. `"init", "gfx"`
fn parse_contexts<'a>(contexts: &'a str, line: &str) -> Result<Vec<&'a str>, String> {
    contexts
        .split(',')
        .map(|context| {
            let context = context.trim().trim_matches('"');
            if SECTION_KINDS.contains(&context) {
                Ok(context)
            } else {
                Err(format!("Unknown context '{context}' in data/: {line}"))
            }
        })
        .collect()
}

/// Builtins that share the same documentation
struct Entry {
    /// The headings, without the `# `
    declarations: Vec<String>,
    doc: String,
}

/// Parses a Markdown file of `data/`. Their syntax is described at the top of these files.
fn parse_entries(path: &str) -> Result<Vec<Entry>, Box<dyn std::error::Error>> {
    let data = fs::read_to_string(env::current_dir()?.join(path))?;
    let mut entries: Vec<Entry> = Vec::new();
    let mut is_code = false;
    for line in data.lines() {
        if line.starts_with("```") {
            is_code = !is_code;
        }
        if let (false, Some(declaration)) = (is_code, line.strip_prefix("# ")) {
            let declaration = declaration.trim().to_string();
            match entries.last_mut() {
                Some(entry) if entry.doc.is_empty() => entry.declarations.push(declaration),
                _ => entries.push(Entry {
                    declarations: vec![declaration],
                    doc: String::new(),
                }),
            }
        } else if let Some(entry) = entries.last_mut() {
            entry.doc.push_str(line);
            entry.doc.push('\n');
        }
    }
    if is_code {
        return Err(format!("Unclosed code block in {path}").into());
    }
    if let Some(entry) = entries.iter().find(|entry| entry.doc.trim().is_empty()) {
        return Err(format!("Not documented in {path}: {:?}", entry.declarations).into());
    }
    Ok(entries)
}

/// Names of builtins, and their documentation
type Docs = Vec<(Vec<String>, String)>;

/// Returns each declaration, whether it's the first one of its entry, and its documentation
fn declarations(entries: &[Entry]) -> impl Iterator<Item = (&str, bool, &str)> {
    entries.iter().flat_map(|entry| {
        let declarations = entry.declarations.iter().enumerate();
        declarations.map(|(idx, line)| (line.as_str(), idx == 0, entry.doc.as_str()))
    })
}

/// Unless `is_first`, the documentation is shared with the previous name
fn add_doc(docs: &mut Docs, name: &str, is_first: bool, doc: &str) {
    match docs.last_mut() {
        Some((names, _)) if !is_first => names.push(name.to_string()),
        _ => docs.push((vec![name.to_string()], doc.to_string())),
    }
}

fn generate_docs(docs: &Docs) -> Result<(), Box<dyn std::error::Error>> {
    let mut writer = get_writer("docs.rs")?;
    let mut seen = BTreeSet::new();
    if let Some(name) = docs
        .iter()
        .flat_map(|(names, _)| names)
        .find(|name| !seen.insert(*name))
    {
        return Err(format!("Declared twice in data/: {name}").into());
    }
    let arms = docs.iter().map(|(names, doc)| {
        let doc = doc.trim();
        quote! { #(#names)|* => #doc }
    });
    let result = quote! {
        /// `name` is lowercase, and `splN` for all the `spl` variables (same for `sliderN` and `regN`)
        fn get_builtin_doc(name: &str) -> Option<&'static str> {
            Some(match name {
                #(#arms,)*
                _ => return None,
            })
        }
    };
    write!(writer, "{}", result)?;
    Ok(())
}

fn generate_options() -> Result<(), Box<dyn std::error::Error>> {
    let mut writer = get_writer("options.rs")?;
    let mut options = Vec::new();
    let mut seen = BTreeSet::new();
    let entries = parse_entries("data/options.md")?;
    for (line, _, doc) in declarations(&entries) {
        let (name, value) = match line.split_once('=') {
            Some((name, value)) => (name, quote! { Some(#value) }),
            None => (line, quote! { None }),
        };
        let is_valid = |c: char| c.is_ascii_alphanumeric() || c == '_';
        if name.is_empty() || !name.chars().all(is_valid) || !seen.insert(name) {
            return Err(format!("Invalid or duplicate option in data/options.md: {line}").into());
        }
        let doc = doc.trim();
        options.push(quote! {
            crate::options::OptionInfo { name: #name, value: #value, doc: #doc }
        });
    }
    let result = quote! {
        const OPTIONS: &[crate::options::OptionInfo] = &[#(#options),*];
    };
    write!(writer, "{}", result)?;
    Ok(())
}

fn generate_variables() -> Result<Docs, Box<dyn std::error::Error>> {
    let mut writer = get_writer("variables.rs")?;
    let mut variables = Vec::new();
    let mut docs = Docs::new();
    for (line, is_first, doc) in declarations(&parse_entries("data/variables.md")?) {
        let mut parsing_rw = false;
        let mut last_index = 0;
        let mut readable = false;
        let mut writable = false;
        let mut name = None;
        let mut contexts = None;
        for (index, char) in line.char_indices() {
            if name.is_none() && char == ' ' {
                name = Some(&line[0..index]);
                last_index = index;
            } else if char == '[' {
                parsing_rw = true;
            } else if parsing_rw && char == ']' {
                parsing_rw = false;
                last_index = index + 1;
            } else if parsing_rw && char == 'r' {
                readable = true;
            } else if parsing_rw && char == 'w' {
                writable = true;
            } else if !parsing_rw && name.is_some() {
                let parsed_contexts = if let Some(excluded) =
                    line[last_index..].trim().strip_prefix('-')
                {
                    if parse_contexts(excluded, line)? != ["init"] {
                        return Err(format!("Only -\"init\" is supported in data/: {line}").into());
                    }
                    vec!["sample", "block", "slider", "serialize", "gfx"]
                } else {
                    parse_contexts(&line[last_index..], line)?
                };
                contexts = Some(quote! {
                    vec![#(#parsed_contexts),*]
                });
                break;
            }
        }
        let contexts = if let Some(contexts) = contexts {
            quote! {
                Some(Context::from_vec(#contexts))
            }
        } else {
            quote! {
                None
            }
        };
        let name = name.filter(|_| readable || writable);
        let name = name.ok_or_else(|| format!("Invalid variable in data/variables.md: {line}"))?;
        add_doc(&mut docs, name, is_first, doc);
        let names: Vec<String> = match name {
            "splN" => (0..MAX_TRACK_CHANNEL_COUNT)
                .map(|i| format!("spl{i}"))
                .collect(),
            "sliderN" => (1..=MAX_SLIDER_COUNT)
                .map(|i| format!("slider{i}"))
                .collect(),
            // Note there's a leading zero in reg01 -> reg09
            "regN" => (0..100).map(|i| format!("reg{i:0>2}")).collect(),
            _ => vec![name.to_string()],
        };
        for name in names {
            variables.push(quote! {
                (String::from(#name), Rc::new(BuiltinVar {
                    name: String::from(#name),
                    context: #contexts,
                    writable: #writable,
                    readable: #readable,
                })),
            });
        }
    }
    let result = quote! {
        use crate::functions::Arg;
        use crate::variables::BuiltinVar;
        fn get_builtin_vars() -> HashMap<String, Rc<BuiltinVar>> {
            HashMap::from([
                #(#variables)*
            ])
        }
    };
    write!(writer, "{}", result)?;
    Ok(docs)
}

/// Finds the descriptions of `params` in the documentation of a function. The syntax is described at the top of
/// `data/functions.md`. Other lists can have the same syntax, so the ones that are not about parameters are ignored.
fn parse_param_docs<'a>(doc: &'a str, params: &[&str]) -> Result<Vec<(&'a str, String)>, String> {
    let mut found: Vec<(&str, String)> = Vec::new();
    // Number of parameters that share the current description
    let mut current = 0;
    for line in doc.lines() {
        if let Some(nested) = line.strip_prefix("  ").filter(|_| current > 0) {
            for (_, text) in found.iter_mut().rev().take(current) {
                text.push('\n');
                text.push_str(nested);
            }
            continue;
        }
        current = 0;
        let Some((names, text)) = line
            .strip_prefix("- `")
            .and_then(|item| item.split_once("`: "))
        else {
            continue;
        };
        let names: Vec<_> = names.split("`, `").collect();
        if !names.iter().any(|name| params.contains(name)) {
            continue;
        }
        for name in names {
            if !params.contains(&name) || found.iter().any(|(other, _)| *other == name) {
                return Err(format!("Unknown or duplicate parameter `{name}`: {line}"));
            }
            found.push((name, text.to_string()));
            current += 1;
        }
    }
    Ok(found)
}

fn generate_functions() -> Result<Docs, Box<dyn std::error::Error>> {
    let mut writer = get_writer("functions.rs")?;
    let mut functions = Vec::new();
    let mut keywords = Vec::new();
    let mut signature_docs = Vec::new();
    let mut docs = Docs::new();
    for (line, is_first, doc) in declarations(&parse_entries("data/functions.md")?) {
        if let Some(signature) = line.strip_suffix("[keyword]") {
            let signature = signature.trim();
            let name = signature.split('(').next().unwrap_or_default();
            add_doc(&mut docs, name, is_first, doc);
            keywords.push(quote! { (#name, #signature) });
            continue;
        }
        let mut name = None;
        let mut parsed_until = 0;
        let mut args = Vec::new();
        let mut arg_names = Vec::new();
        let mut optional = false;
        let mut contexts: Option<Vec<&str>> = None;
        let mut has_side_effects = false;
        let functions_count = functions.len();
        for (index, char) in line.char_indices() {
            if index == 0 && char == '*' {
                has_side_effects = true;
                parsed_until = 1;
                continue;
            }
            if name.is_none() {
                if char == '(' {
                    let start = if has_side_effects { 1 } else { 0 };
                    name = Some(&line[start..index]);
                    parsed_until = index + 1;
                }
                continue;
            }
            if char == ',' || char == ']' || char == ')' {
                let mut arg = line[parsed_until..index].trim();
                if !arg.is_empty() {
                    // Keep the potential `#` but not the potential `*`
                    let is_str = arg.starts_with('#');
                    let is_ref = arg.ends_with('*');
                    if is_ref {
                        arg = &arg[0..arg.len() - 1];
                    }
                    arg_names.push(arg);
                    args.push(quote! {
                        Arg {
                            location: None,
                            name: RcSubString::from_str(#arg),
                            is_str: #is_str,
                            optional: #optional,
                            is_ref: #is_ref,
                        }
                    });
                }
                parsed_until = index + 1;
                if char != ')' {
                    continue;
                }
                let attributes = line[parsed_until..].trim();
                let without_hidden = attributes.strip_prefix("[hidden]");
                let is_hidden = without_hidden.is_some();
                let context_str = without_hidden.unwrap_or(attributes).trim();
                if !context_str.is_empty() {
                    contexts = Some(parse_contexts(context_str, line)?);
                }
                let contexts = if let Some(contexts) = &contexts {
                    quote! {
                        MaybeContext::Some(Context::from_vec(vec![#(#contexts),*]))
                    }
                } else {
                    quote! {
                        MaybeContext::None
                    }
                };
                let uuid = Uuid::new_v4().to_string();
                add_doc(&mut docs, name.unwrap_or_default(), is_first, doc);
                let param_docs = parse_param_docs(doc, &arg_names)
                    .map_err(|error| format!("{error} in data/functions.md: {line}"))?;
                let is_documented = |arg: &&str| param_docs.iter().any(|(name, _)| name == arg);
                if let Some(arg) = arg_names.iter().find(|arg| !is_documented(arg))
                    && !is_hidden
                {
                    return Err(format!(
                        "Parameter `{arg}` is not documented in data/functions.md: {line}"
                    )
                    .into());
                }
                let summary = doc.split("\n\n").next().unwrap_or_default().trim();
                let param_docs = param_docs
                    .iter()
                    .map(|(name, text)| quote! { (#name, #text) });
                signature_docs.push(quote! { #name => (#summary, &[#(#param_docs),*]) });
                functions.push(quote! {
                    Rc::new(Fun {
                        uuid: uuid!(#uuid),
                        is_builtin: true,
                        location: None,
                        modifiers: indexmap::IndexMap::new(),
                        name: RcSubString::from_str(#name),
                        args: vec![#(#args),*],
                        context: #contexts,
                        scope: FunScope::default(),
                        has_side_effects: #has_side_effects,
                        is_hidden: #is_hidden,
                    })
                });
                break;
            }
            if !optional && char == '[' {
                optional = true;
                parsed_until = index + 1;
                continue;
            }
        }
        if functions.len() == functions_count {
            return Err(format!("Invalid function in data/functions.md: {line}").into());
        }
    }
    let result = quote! {
        use uuid::uuid;
        use std::rc::Rc;
        use crate::context::{Context, MaybeContext};
        use crate::functions::Fun;
        use crate::scopes::FunScope;
        /// Name and signature of the functions that are part of the syntax, so they are not in `get_builtin_funs`
        const BUILTIN_KEYWORDS: &[(&str, &str)] = &[#(#keywords),*];
        /// First paragraph of the documentation of a function, and description of its parameters
        fn get_signature_doc(name: &str) -> Option<(&'static str, &'static [(&'static str, &'static str)])> {
            Some(match name {
                #(#signature_docs,)*
                _ => return None,
            })
        }
        pub fn get_builtin_funs() -> Vec<Rc<Fun>> {
            vec![
                #(#functions),*
            ]
        }
    };

    write!(writer, "{}", result)?;
    Ok(docs)
}

/// Path in `bin/`, and file name to copy it to. `cfg!` would be about the machine that builds, not about the target.
fn get_eel_pp() -> Result<(&'static str, &'static str), Box<dyn Error>> {
    let os = env::var("CARGO_CFG_TARGET_OS")?;
    let arch = env::var("CARGO_CFG_TARGET_ARCH")?;
    Ok(match (os.as_str(), arch.as_str()) {
        // Windows emulates x64 on ARM
        ("windows", "x86_64" | "aarch64") => ("bin/eel_pp_win.exe", "eel_pp.exe"),
        ("linux", "x86_64") => ("bin/eel_pp_linux", "eel_pp"),
        ("linux", "aarch64") => ("bin/eel_pp_linux_arm64", "eel_pp"),
        ("macos", "x86_64") => ("bin/eel_pp_macos", "eel_pp"),
        ("macos", "aarch64") => ("bin/eel_pp_macos_arm64", "eel_pp"),
        _ => return Err(format!("no eel_pp binary for {os} {arch}").into()),
    })
}

/// Copies it next to the executable, and to `OUT_DIR` for the tests
fn copy_eel_pp_to_output() -> Result<(), Box<dyn Error>> {
    let (source, name) = get_eel_pp()?;
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    // Cargo doesn't tell where the executable will be. `OUT_DIR` is `{profile_dir}/build/{package}-{hash}/out`, or
    // `{profile_dir}/build/{package}/{hash}/out` in recent versions.
    let profile_dir = out_dir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
        .ok_or_else(|| format!("no build directory in {}", out_dir.display()))?;
    for dir in [profile_dir, &out_dir] {
        fs::copy(source, dir.join(name)).map_err(|error| format!("{source}: {error}"))?;
    }
    Ok(())
}
