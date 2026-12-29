//! The library runs inside long-lived processes (e.g. a language server), on code that is being typed.
//! No source text should be able to make it panic, however broken it is.
//!
//! `JSFX_FUZZ_ITERATIONS` sets the number of random mutations (and `JSFX_FUZZ_SEED` the seed), for longer runs.

use crate::IssueKind;
use crate::file::File;
use crate::issue::write_report;
use crate::lsp::completion::Completer;
use crate::lsp::program_symbols::Linked;
use crate::lsp::settings::HintSettings;
use crate::lsp::symbol::{Builtins, Document};
use crate::lsp::worker::diagnostics_in;
use crate::lsp::{
    colors, definition, hover, inlay_hints, lenses, outline, quick_fixes, references, rename,
    semantic_tokens, signature_help,
};
use lsp_types::{Color, Diagnostic, NumberOrString, Position, Range, Url};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

const CORPUS: [&str; 4] = [
    "desc:Test é\nslider1:foo=1.5<0,10,1{a,b,c}>Bar\nslider2:/path:default:desc\nslider3:0,Rate\noptions:gmem=x\nin_pin:left\nimport x.jsfx-inc\n\n@init\nfunction foo(a, b*, #s) local(x, y) global(g*, h) instance(i j.k) (\n  this.z = a + b.c; i.q = 1; this..up = 2; x = y ? a : b.d;\n);\nfunction bar() ( this.foo(1, this.w, #t); this..in.foo(1, q, #t); inst.a.b.foo(2, r, \"s\"); );\nobj.sub.bar();\n@slider\nfoo = slider1 % 3;\n@sample\nspl0 *= foo;\n",
    "@init\nx = (1 + 2) * 3 / 4 - 5 ^ 2 % 7;\nx <<= 1;\ny = 1 << 3 >> 1 & 2 | 4 ~ 5;\nz = x == y && !x || y !== 2;\nx %= 2; x |= 1; x &= 3; x ~= 1; x ^= 2;\nx[1] = y[]; #str = \"a\" \"b\"; 'c'; $'c'; $xFF; $~7; $pi;\nwhile (x > 0) ( x -= 1; );\nloop(10, x += 1;);\nsprintf(#s, \"%{é}d %d %%\", x);\nx ? y : z;\nx ? : z;\nx ? y;\n",
    "@init\n@sample\r\nfunction f() ( spl(0) + 1 );\r\nf();\r\n@gfx 100 200 // c\r\ngfx_x = 1; mouse_x; gfx_set(.5, 1 /* é */); gfx_set(1/2, gfx_x, 0); gfx_setpixel(1, 0, .5);\r\ngfx_clear = 1 + 2*256 + 3*65536; gfx_clear = 0xFF; gfx_r = gfx_g = .5; gfx_b = 1; gfx_a = 1/2;\r\n@block\n/* é😀 */ a.b.c = 1;\n@unknown\n",
    "desc:x\n@init\nfunction while(a) (a); function loop(a,b) (a;); function g(,,a,,b,) local(,) (;);\nfunction h this.a(b*) (b.c.d = 1; b = 2);\nh.i.g(1 ? 2 : k, n.o);\nthis.x = 1; _global.a = 2; reg01 = 3; slider300 = 1; slider7 = 2;\n",
];

const SNIPPETS: [&str; 46] = [
    "<? printf(\"é\\n\") ?>",
    "<? _suppress = 1; ?>",
    "\r",
    "\n",
    "\r\n",
    "\t",
    " ",
    "é",
    "😀",
    "\u{feff}",
    "\0",
    "(",
    ")",
    "[",
    "]",
    "?",
    ":",
    ";",
    ",",
    ".",
    "..",
    "...",
    "\"",
    "'",
    "\\",
    "#",
    "$",
    "$'",
    "*",
    "/*",
    "//",
    "\n@",
    "\n@init",
    "\n@inité",
    "\n@gfx é",
    "%0",
    " << 99",
    "%{",
    "this.",
    "this..",
    "function ",
    "slider1:",
    "<",
    ">",
    "{",
    "=",
];

fn exercise(source: &str) {
    let (program, issues) = File::lint_with_default_config(source);
    for hints in
        inlay_hints::inlay_hints(&program, &issues, &program.files, &HintSettings::default())
    {
        colors::document_colors(source, &hints.colors);
    }
    let issues = issues.into_issues();
    let _ = write_report(&issues, &mut std::io::sink());
    let completer = Completer::new(true);
    let builtins = Builtins::new();
    let linked = Linked::default();
    let document = Document::new(source, &linked, &builtins);
    outline::outline(&document);
    let uri = Url::parse("untitled:a").unwrap();
    lenses::find(&document, &uri);
    let globals = document.codes.iter().flat_map(|code| &code.globals);
    let mut diagnostics: Vec<_> = globals
        .map(|name| Diagnostic {
            range: document.place_of(None, name).range,
            code: Some(NumberOrString::String("inaccessible_global".to_string())),
            ..Default::default()
        })
        .collect();
    for file in &program.files {
        diagnostics.extend(diagnostics_in(file, &issues));
    }
    quick_fixes::find(&document, &uri, &diagnostics);
    semantic_tokens::semantic_tokens(&document);
    for (line_idx, line) in source.split('\n').enumerate() {
        for column in [0, line.len() / 2, line.len()] {
            let position = Position::new(
                u32::try_from(line_idx).unwrap(),
                u32::try_from(column).unwrap(),
            );
            completer.complete(source, position, &linked);
            definition::find(&document, position);
            references::find(&document, position, true);
            let _ = rename::prepare(&document, position);
            quick_fixes::conversions(&document, &uri, Range::new(position, position));
            if column == 0 {
                // Slower, as it parses the code
                let end = Position::new(position.line, u32::MAX);
                quick_fixes::extractions(&document, &uri, Range::new(position, end), true);
            }
            for new_name in ["new", "b"] {
                let _ = rename::rename(&document, position, new_name);
            }
            hover::hover(&document, position, None);
            hover::add_this_objects(&document, position, &mut Vec::new());
            signature_help::signature_help(&document, position);
            definition::import_at(source, position);
            let color = Color {
                red: 0.2,
                green: 0.5,
                blue: 1.0,
                alpha: 0.5,
            };
            colors::color_presentations(source, Range::new(position, position), color);
        }
    }
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, max: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 16).unwrap() % max.max(1)
    }
    fn boundary(&mut self, source: &str) -> usize {
        let mut pos = self.below(source.len() + 1);
        while !source.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    }
    fn mutate(&mut self, source: &mut String) {
        for _ in 0..=self.below(4) {
            let (a, b) = (self.boundary(source), self.boundary(source));
            let (start, end) = (a.min(b), a.max(b));
            match self.below(8) {
                0 => source.truncate(end),
                1 => source.replace_range(..start, ""),
                2 => {
                    let copy = source[start..end].to_string();
                    let at = self.boundary(source);
                    if source.len() < 3000 {
                        source.insert_str(at, &copy);
                    }
                }
                3 => {
                    let mut end = (start + 1 + self.below(12)).min(source.len());
                    while !source.is_char_boundary(end) {
                        end += 1;
                    }
                    source.replace_range(start..end, "");
                }
                _ => source.insert_str(start, SNIPPETS[self.below(SNIPPETS.len())]),
            }
        }
    }
}

/// Runs every source, and fails with one example per distinct panic location.
fn assert_no_panics(sources: &[String]) {
    static LAST_PANIC: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            let name = thread.name().unwrap_or_default();
            if name.starts_with("no-panic") {
                LAST_PANIC
                    .lock()
                    .unwrap()
                    .insert(name.to_string(), info.to_string());
            } else {
                previous(info);
            }
        }));
    });

    static RUN: AtomicUsize = AtomicUsize::new(0);
    let run = RUN.fetch_add(1, Ordering::Relaxed);
    let next = AtomicUsize::new(0);
    let failures = Mutex::new(BTreeMap::<String, String>::new());
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
    std::thread::scope(|scope| {
        for i in 0..threads {
            let (next, failures) = (&next, &failures);
            let name = format!("no-panic-{run}-{i}");
            std::thread::Builder::new()
                .name(name.clone())
                .spawn_scoped(scope, move || {
                    while let Some(source) = sources.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if catch_unwind(AssertUnwindSafe(|| exercise(source))).is_err() {
                            let panic =
                                LAST_PANIC.lock().unwrap().remove(&name).unwrap_or_default();
                            let mut failures = failures.lock().unwrap();
                            let example = failures.entry(panic).or_insert_with(|| source.clone());
                            if source.len() < example.len() {
                                example.clone_from(source);
                            }
                        }
                    }
                })
                .unwrap();
        }
    });
    let failures = failures.into_inner().unwrap();
    assert!(
        failures.is_empty(),
        "{} panics: {failures:#?}",
        failures.len()
    );
}

/// Inputs that used to crash
#[test]
fn known_crashes() {
    let sources = [
        "@init\n@sample\nspl0 = 1;\n",
        "@init\nx = 5 % 0;",
        "@init\nx = 5; x %= 0;",
        "@init\nx = 1 << 40;",
        "@init\nx = 1;\ré\n",
        "@init\n/* é😀 *\n/* éthis.😀 */ a.b.c = 1;\n",
        "desc:a\n@init\nx=1;\n@inité\ny=2;\n",
        "desc:a\n@init\nx = 1;\n@sample\ny = (1",
        "@init\na<? printf(\"bc\") ?>;\nx = 1;",
        "@init\nfunction f(\n[);\nfunction g() ) ( é;\n}\"",
        &format!("@init\nfoo(\"{}\"); a.b(1);", "é".repeat(100)),
        &format!("@init\n{} = 1;", "a".repeat(20_000)),
    ];
    assert_no_panics(&sources.map(String::from));
}

#[test]
fn deep_nesting() {
    // Runs in a thread with the default stack size (2 MiB)
    let analyze = |code: String| File::lint_with_default_config(&format!("@init\nx = {code};")).1;
    for depth in [100, 2_000] {
        let is_too_deep = depth == 2_000;
        for code in [
            format!("{}1{}", "(".repeat(depth), ")".repeat(depth)),
            format!("{}1", "-".repeat(depth)),
            format!("{}1", "1 + ".repeat(depth)),
            format!("{}1{}", "sin(".repeat(depth), ")".repeat(depth)),
        ] {
            assert_eq!(analyze(code).has(&IssueKind::ParseError), is_too_deep);
        }
    }
}

#[test]
fn unfinished_code() {
    // Every prefix of a line, as if the last line of the file was being typed
    let mut sources = Vec::new();
    for source in CORPUS {
        for (idx, _) in source.char_indices().step_by(11) {
            sources.push(source[..idx].to_string());
        }
    }
    assert_no_panics(&sources);
}

#[test]
fn random_mutations() {
    let from_env =
        |name, default| std::env::var(name).map_or(default, |value| value.parse::<u64>().unwrap());
    let iterations = from_env("JSFX_FUZZ_ITERATIONS", 100);
    let mut rng = Rng(from_env("JSFX_FUZZ_SEED", 0x9E37_79B9_7F4A_7C15).max(1));
    let sources: Vec<_> = (0..iterations)
        .map(|_| {
            let mut source = CORPUS[rng.below(CORPUS.len())].to_string();
            rng.mutate(&mut source);
            source
        })
        .collect();
    assert_no_panics(&sources);
}
