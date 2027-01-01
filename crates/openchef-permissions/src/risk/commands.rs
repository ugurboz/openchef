//! The argument tables of the built-in routine commands (D-044). A table lists only the
//! options that neither run another program nor reach outside the values it marks as
//! paths; everything else is critical.

use super::args::{DashDash, Spec, Takes, Words};

use Takes::{InlineText, Nothing as N, Read, Text as T, Write};

/// What `cargo test` and `cargo nextest` pass on to the test binary after `--`.
static CARGO_TEST_REST: Spec = Spec {
    long: &[
        ("nocapture", N),
        ("no-capture", N),
        ("ignored", N),
        ("include-ignored", N),
        ("exact", N),
        ("test-threads", T),
        ("quiet", N),
        ("show-output", N),
        ("skip", T),
        ("list", N),
        ("color", T),
    ],
    short: &[('q', N)],
    words: Words::Text,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

/// Lint levels `cargo clippy` passes on after `--`.
static CLIPPY_REST: Spec = Spec {
    long: &[("deny", T), ("warn", T), ("allow", T), ("forbid", T)],
    short: &[('D', T), ('W', T), ('A', T), ('F', T)],
    words: Words::None,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

/// What `cargo fmt` passes on to rustfmt after `--`.
static RUSTFMT_REST: Spec = Spec {
    long: &[("check", N), ("edition", T)],
    short: &[],
    words: Words::Write,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

/// Options of the cargo subcommands that build, test, lint, format or document.
/// `--config`, `-Z`, `--fix` and `--open` are missing on purpose.
const CARGO_LONG: &[(&str, Takes)] = &[
    ("release", N),
    ("workspace", N),
    ("all", N),
    ("all-targets", N),
    ("lib", N),
    ("bins", N),
    ("tests", N),
    ("benches", N),
    ("examples", N),
    ("all-features", N),
    ("no-default-features", N),
    ("locked", N),
    ("frozen", N),
    ("offline", N),
    ("quiet", N),
    ("verbose", N),
    ("no-run", N),
    ("no-fail-fast", N),
    ("doc", N),
    ("check", N),
    ("keep-going", N),
    ("no-deps", N),
    ("document-private-items", N),
    ("package", T),
    ("exclude", T),
    ("bin", T),
    ("test", T),
    ("example", T),
    ("bench", T),
    ("features", T),
    ("target", T),
    ("jobs", T),
    ("profile", T),
    ("cargo-profile", T),
    ("message-format", T),
    ("color", T),
    ("manifest-path", Read),
    ("target-dir", Write),
    // cargo-nextest
    ("no-capture", N),
    ("nocapture", N),
    ("run-ignored", T),
    ("failure-output", T),
    ("success-output", T),
    ("status-level", T),
    ("final-status-level", T),
    ("hide-progress-bar", N),
    ("retries", T),
    ("filterset", T),
    ("filter-expr", T),
    ("test-threads", T),
    ("no-tests", T),
    ("partition", T),
];

const CARGO_SHORT: &[(char, Takes)] = &[
    ('p', T),
    ('F', T),
    ('j', T),
    ('q', N),
    ('v', N),
    ('r', N),
    ('E', T),
    ('P', T),
];

static CARGO_TEST: Spec = Spec {
    long: CARGO_LONG,
    short: CARGO_SHORT,
    words: Words::Text,
    dashdash: DashDash::Pass(&CARGO_TEST_REST),
    single_dash_long: false,
};

static CARGO_CLIPPY: Spec = Spec {
    long: CARGO_LONG,
    short: CARGO_SHORT,
    words: Words::None,
    dashdash: DashDash::Pass(&CLIPPY_REST),
    single_dash_long: false,
};

static CARGO_FMT: Spec = Spec {
    long: CARGO_LONG,
    short: CARGO_SHORT,
    words: Words::None,
    dashdash: DashDash::Pass(&RUSTFMT_REST),
    single_dash_long: false,
};

static CARGO_OTHER: Spec = Spec {
    long: CARGO_LONG,
    short: CARGO_SHORT,
    words: Words::None,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

/// What a package script gets after `--`: its own business, paths checked.
static SCRIPT_REST: Spec = Spec {
    long: &[],
    short: &[],
    words: Words::Loose,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

/// `npm|pnpm|yarn test|run <script>`: the project's own scripts.
static NODE_SCRIPTS: Spec = Spec {
    long: &[
        ("silent", N),
        ("if-present", N),
        ("workspaces", N),
        ("workspace", T),
        ("recursive", N),
        ("filter", T),
        ("prefix", Read),
        ("dir", Read),
    ],
    short: &[('s', N), ('w', T), ('r', N), ('C', Read)],
    words: Words::Text,
    dashdash: DashDash::Pass(&SCRIPT_REST),
    single_dash_long: false,
};

/// `go build|test|vet|fmt`. `-exec`, `-toolexec`, `-ldflags`, `-gcflags`, `-overlay`,
/// `-modfile` and `-args` are missing on purpose.
static GO: Spec = Spec {
    long: &[
        ("v", N),
        ("x", N),
        ("n", N),
        ("race", N),
        ("run", T),
        ("skip", T),
        ("count", T),
        ("timeout", T),
        ("cover", N),
        ("covermode", T),
        ("coverpkg", T),
        ("coverprofile", Write),
        ("short", N),
        ("tags", T),
        ("p", T),
        ("o", Write),
        ("bench", T),
        ("benchtime", T),
        ("benchmem", N),
        ("failfast", N),
        ("json", N),
        ("mod", T),
        ("trimpath", N),
        ("shuffle", T),
        ("parallel", T),
        ("cpu", T),
    ],
    short: &[],
    words: Words::GoPackages,
    dashdash: DashDash::Refuse,
    single_dash_long: true,
};

/// `pytest`. `-p` (load a plugin) and `-o` (override the configuration) are missing on
/// purpose.
static PYTEST: Spec = Spec {
    long: &[
        ("quiet", N),
        ("verbose", N),
        ("exitfirst", N),
        ("capture", T),
        ("maxfail", T),
        ("tb", T),
        ("lf", N),
        ("last-failed", N),
        ("ff", N),
        ("failed-first", N),
        ("co", N),
        ("collect-only", N),
        ("no-header", N),
        ("durations", T),
        ("basetemp", Write),
        ("junitxml", Write),
        ("junit-xml", Write),
        ("rootdir", Read),
        ("config-file", Read),
        ("strict-markers", N),
        ("disable-warnings", N),
        ("showlocals", N),
        ("deselect", T),
        ("ignore", Read),
        ("numprocesses", T),
        ("sw", N),
        ("stepwise", N),
        ("color", T),
        ("runxfail", N),
    ],
    short: &[
        ('q', N),
        ('v', N),
        ('x', N),
        ('s', N),
        ('l', N),
        ('k', T),
        ('m', T),
        ('n', T),
        ('r', T),
        ('c', Read),
    ],
    words: Words::PyTests,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `ruff check|format`; `--config` (a path or inline settings) is missing on purpose.
static RUFF: Spec = Spec {
    long: &[
        ("fix", N),
        ("no-fix", N),
        ("unsafe-fixes", N),
        ("diff", N),
        ("check", N),
        ("quiet", N),
        ("statistics", N),
        ("show-fixes", N),
        ("no-cache", N),
        ("exit-zero", N),
        ("select", T),
        ("ignore", T),
        ("extend-select", T),
        ("extend-ignore", T),
        ("exclude", T),
        ("extend-exclude", T),
        ("output-format", T),
        ("line-length", T),
        ("target-version", T),
        ("cache-dir", Write),
    ],
    short: &[('q', N)],
    words: Words::Write,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `tsc`; `--watch` (never ends) is missing on purpose.
static TSC: Spec = Spec {
    long: &[
        ("noEmit", N),
        ("noEmitOnError", N),
        ("pretty", N),
        ("strict", N),
        ("incremental", N),
        ("composite", N),
        ("listFiles", N),
        ("skipLibCheck", N),
        ("declaration", N),
        ("esModuleInterop", N),
        ("resolveJsonModule", N),
        ("build", N),
        ("verbose", N),
        ("force", N),
        ("project", Read),
        ("outDir", Write),
        ("target", T),
        ("module", T),
        ("moduleResolution", T),
        ("lib", T),
        ("jsx", T),
    ],
    short: &[('p', Read), ('b', N)],
    words: Words::Read,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

/// `eslint`; a formatter, configuration or rules directory loads code, so those values
/// are paths that must stay in the workspace.
static ESLINT: Spec = Spec {
    long: &[
        ("fix", N),
        ("fix-dry-run", N),
        ("quiet", N),
        ("cache", N),
        ("color", N),
        ("no-color", N),
        ("no-eslintrc", N),
        ("no-ignore", N),
        ("no-inline-config", N),
        ("no-error-on-unmatched-pattern", N),
        ("report-unused-disable-directives", N),
        ("ext", T),
        ("max-warnings", T),
        ("config", Read),
        ("format", Read),
        ("rulesdir", Read),
        ("ignore-path", Read),
        ("cache-location", Write),
        ("output-file", Write),
    ],
    short: &[('c', Read), ('f', Read), ('o', Write)],
    words: Words::Write,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `prettier`; a plugin or configuration loads code, so those values are paths.
static PRETTIER: Spec = Spec {
    long: &[
        ("check", N),
        ("write", N),
        ("list-different", N),
        ("no-config", N),
        ("cache", N),
        ("single-quote", N),
        ("no-error-on-unmatched-pattern", N),
        ("log-level", T),
        ("print-width", T),
        ("tab-width", T),
        ("end-of-line", T),
        ("parser", T),
        ("config", Read),
        ("ignore-path", Read),
        ("plugin", Read),
    ],
    short: &[('c', N), ('w', N), ('l', N)],
    words: Words::Write,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `make [target…]`: the project's own Makefile; another Makefile or directory must be
/// in the workspace.
static MAKE: Spec = Spec {
    long: &[
        ("jobs", T),
        ("keep-going", N),
        ("silent", N),
        ("quiet", N),
        ("dry-run", N),
        ("always-make", N),
        ("question", N),
        ("no-print-directory", N),
        ("file", Read),
        ("makefile", Read),
        ("directory", Read),
    ],
    short: &[
        ('j', T),
        ('k', N),
        ('s', N),
        ('n', N),
        ('B', N),
        ('q', N),
        ('f', Read),
        ('C', Read),
    ],
    words: Words::MakeTargets,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

/// `mypy`; its configuration can load a plugin, so that value is a path.
/// `--install-types` and `--python-executable` are missing on purpose.
static MYPY: Spec = Spec {
    long: &[
        ("strict", N),
        ("pretty", N),
        ("ignore-missing-imports", N),
        ("no-error-summary", N),
        ("show-error-codes", N),
        ("check-untyped-defs", N),
        ("explicit-package-bases", N),
        ("python-version", T),
        ("config-file", Read),
        ("cache-dir", Write),
    ],
    short: &[],
    words: Words::Read,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

/// `rustfmt`; `--config` and `--config-path` are missing on purpose.
static RUSTFMT: Spec = Spec {
    long: &[("check", N), ("edition", T)],
    short: &[],
    words: Words::Write,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

static WHICH: Spec = Spec {
    long: &[],
    short: &[('a', N), ('s', N)],
    words: Words::Text,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

static LS: Spec = Spec {
    long: &[
        ("all", N),
        ("almost-all", N),
        ("human-readable", N),
        ("recursive", N),
        ("reverse", N),
        ("color", InlineText),
    ],
    short: &[
        ('a', N),
        ('A', N),
        ('l', N),
        ('h', N),
        ('R', N),
        ('r', N),
        ('t', N),
        ('S', N),
        ('s', N),
        ('1', N),
        ('d', N),
        ('F', N),
        ('i', N),
        ('G', N),
        ('g', N),
        ('n', N),
        ('o', N),
        ('p', N),
    ],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

static CAT: Spec = Spec {
    long: &[("number", N), ("show-all", N)],
    short: &[
        ('n', N),
        ('A', N),
        ('b', N),
        ('e', N),
        ('E', N),
        ('s', N),
        ('T', N),
        ('v', N),
    ],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `head` and `tail`; `tail -f` (never ends) is missing on purpose. `-5` is `-n 5`.
static HEAD_TAIL: Spec = Spec {
    long: &[("lines", T), ("bytes", T), ("quiet", N), ("verbose", N)],
    short: &[
        ('n', T),
        ('c', T),
        ('q', N),
        ('v', N),
        ('0', N),
        ('1', N),
        ('2', N),
        ('3', N),
        ('4', N),
        ('5', N),
        ('6', N),
        ('7', N),
        ('8', N),
        ('9', N),
    ],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `wc`; `--files0-from` is missing on purpose.
static WC: Spec = Spec {
    long: &[
        ("lines", N),
        ("words", N),
        ("bytes", N),
        ("chars", N),
        ("max-line-length", N),
    ],
    short: &[('l', N), ('w', N), ('c', N), ('m', N), ('L', N)],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `nl`: `cat` with line numbers, how Codex reads a file.
static NL: Spec = Spec {
    long: &[],
    short: &[
        ('b', T),
        ('d', T),
        ('f', T),
        ('h', T),
        ('i', T),
        ('l', T),
        ('n', T),
        ('s', T),
        ('v', T),
        ('w', T),
        ('p', N),
    ],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `sort`; `-o`, `-T`, `--compress-program` and `--files0-from` are missing on purpose.
static SORT: Spec = Spec {
    long: &[("reverse", N), ("unique", N), ("numeric-sort", N)],
    short: &[
        ('b', N),
        ('c', N),
        ('d', N),
        ('f', N),
        ('g', N),
        ('h', N),
        ('i', N),
        ('n', N),
        ('r', N),
        ('s', N),
        ('u', N),
        ('V', N),
        ('k', T),
        ('t', T),
    ],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `uniq` in a pipe only: its second word is a file it writes.
static UNIQ: Spec = Spec {
    long: &[("count", N)],
    short: &[('c', N), ('d', N), ('i', N), ('u', N)],
    words: Words::None,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

static CUT: Spec = Spec {
    long: &[],
    short: &[('b', T), ('c', T), ('d', T), ('f', T), ('s', N)],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

static TR: Spec = Spec {
    long: &[],
    short: &[('c', N), ('C', N), ('d', N), ('s', N)],
    words: Words::Text,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

static GREP: Spec = Spec {
    long: &[
        ("recursive", N),
        ("line-number", N),
        ("ignore-case", N),
        ("files-with-matches", N),
        ("files-without-match", N),
        ("count", N),
        ("word-regexp", N),
        ("line-regexp", N),
        ("fixed-strings", N),
        ("extended-regexp", N),
        ("perl-regexp", N),
        ("invert-match", N),
        ("with-filename", N),
        ("no-filename", N),
        ("only-matching", N),
        ("quiet", N),
        ("silent", N),
        ("text", N),
        ("null", N),
        ("color", InlineText),
        ("colour", InlineText),
        ("include", T),
        ("exclude", T),
        ("exclude-dir", T),
        ("regexp", T),
        ("max-count", T),
        ("context", T),
        ("after-context", T),
        ("before-context", T),
        ("binary-files", T),
        ("file", Read),
    ],
    short: &[
        ('r', N),
        ('R', N),
        ('i', N),
        ('n', N),
        ('v', N),
        ('l', N),
        ('L', N),
        ('c', N),
        ('w', N),
        ('x', N),
        ('H', N),
        ('h', N),
        ('o', N),
        ('s', N),
        ('E', N),
        ('F', N),
        ('P', N),
        ('q', N),
        ('I', N),
        ('Z', N),
        ('z', N),
        ('a', N),
        ('b', N),
        ('e', T),
        ('m', T),
        ('A', T),
        ('B', T),
        ('C', T),
        ('f', Read),
    ],
    words: Words::Search,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `rg`; `--pre` (runs a command), `-z` (runs decompressors) and `-L` (follows
/// symlinks out of the workspace) are missing on purpose.
static RG: Spec = Spec {
    long: &[
        ("hidden", N),
        ("no-ignore", N),
        ("files", N),
        ("type-list", N),
        ("line-number", N),
        ("ignore-case", N),
        ("smart-case", N),
        ("fixed-strings", N),
        ("count", N),
        ("files-with-matches", N),
        ("word-regexp", N),
        ("invert-match", N),
        ("no-heading", N),
        ("heading", N),
        ("with-filename", N),
        ("no-filename", N),
        ("only-matching", N),
        ("json", N),
        ("multiline", N),
        ("glob", T),
        ("iglob", T),
        ("type", T),
        ("type-not", T),
        ("max-count", T),
        ("max-depth", T),
        ("context", T),
        ("after-context", T),
        ("before-context", T),
        ("regexp", T),
        ("color", T),
        ("sort", T),
        ("file", Read),
    ],
    short: &[
        ('i', N),
        ('n', N),
        ('l', N),
        ('w', N),
        ('v', N),
        ('c', N),
        ('F', N),
        ('U', N),
        ('u', N),
        ('S', N),
        ('H', N),
        ('I', N),
        ('o', N),
        ('0', N),
        ('.', N),
        ('e', T),
        ('g', T),
        ('t', T),
        ('T', T),
        ('m', T),
        ('A', T),
        ('B', T),
        ('C', T),
        ('j', T),
        ('M', T),
        ('f', Read),
    ],
    words: Words::Search,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `mkdir`; `-m` (a mode change) is missing on purpose.
static MKDIR: Spec = Spec {
    long: &[("parents", N), ("verbose", N)],
    short: &[('p', N), ('v', N)],
    words: Words::Write,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

static TOUCH: Spec = Spec {
    long: &[("no-create", N), ("date", T), ("reference", Read)],
    short: &[
        ('a', N),
        ('c', N),
        ('m', N),
        ('d', T),
        ('t', T),
        ('r', Read),
    ],
    words: Words::Write,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `cp`; `-L`/`-H` (copy what symlinks point to, possibly outside) are missing on
/// purpose.
static CP: Spec = Spec {
    long: &[
        ("recursive", N),
        ("archive", N),
        ("force", N),
        ("interactive", N),
        ("no-clobber", N),
        ("verbose", N),
        ("no-dereference", N),
        ("no-target-directory", N),
        ("preserve", InlineText),
        ("update", InlineText),
        ("backup", InlineText),
        ("suffix", T),
        ("target-directory", Write),
    ],
    short: &[
        ('r', N),
        ('R', N),
        ('a', N),
        ('f', N),
        ('i', N),
        ('n', N),
        ('p', N),
        ('v', N),
        ('u', N),
        ('P', N),
        ('T', N),
        ('S', T),
        ('t', Write),
    ],
    words: Words::Copy,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `mv`: every operand changes (the sources disappear).
static MV: Spec = Spec {
    long: &[
        ("force", N),
        ("interactive", N),
        ("no-clobber", N),
        ("verbose", N),
        ("no-target-directory", N),
        ("update", InlineText),
        ("backup", InlineText),
        ("suffix", T),
        ("target-directory", Write),
    ],
    short: &[
        ('f', N),
        ('i', N),
        ('n', N),
        ('v', N),
        ('u', N),
        ('T', N),
        ('S', T),
        ('t', Write),
    ],
    words: Words::Write,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

/// `rm` without recursion.
static RM: Spec = Spec {
    long: &[
        ("force", N),
        ("verbose", N),
        ("dir", N),
        ("interactive", InlineText),
    ],
    short: &[('f', N), ('i', N), ('v', N), ('d', N)],
    words: Words::Write,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: false,
};

static PWD: Spec = Spec {
    long: &[],
    short: &[('L', N), ('P', N)],
    words: Words::None,
    dashdash: DashDash::Refuse,
    single_dash_long: false,
};

/// The read-only cmdlets (D-072): PowerShell parameters take one dash, and the
/// splitter gives them in lower case.
static GET_CONTENT: Spec = Spec {
    long: &[
        ("path", Read),
        ("literalpath", Read),
        ("erroraction", T),
        ("ea", T),
        ("raw", N),
        ("totalcount", T),
        ("head", T),
        ("first", T),
        ("tail", T),
        ("last", T),
        ("encoding", T),
        ("readcount", T),
        ("delimiter", T),
    ],
    short: &[],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: true,
};

static GET_CHILDITEM: Spec = Spec {
    long: &[
        ("path", Read),
        ("literalpath", Read),
        ("erroraction", T),
        ("ea", T),
        ("filter", T),
        ("include", T),
        ("exclude", T),
        ("recurse", N),
        ("depth", T),
        ("force", N),
        ("name", N),
        ("file", N),
        ("directory", N),
        ("hidden", N),
    ],
    short: &[],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: true,
};

static SELECT_STRING: Spec = Spec {
    long: &[
        ("path", Read),
        ("literalpath", Read),
        ("erroraction", T),
        ("ea", T),
        ("pattern", T),
        ("simplematch", N),
        ("casesensitive", N),
        ("context", T),
        ("list", N),
        ("notmatch", N),
        ("quiet", N),
        ("allmatches", N),
        ("encoding", T),
        ("include", T),
        ("exclude", T),
        ("raw", N),
    ],
    short: &[],
    words: Words::Search,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: true,
};

static TEST_PATH: Spec = Spec {
    long: &[
        ("path", Read),
        ("literalpath", Read),
        ("erroraction", T),
        ("ea", T),
        ("pathtype", T),
        ("isvalid", N),
        ("filter", T),
        ("include", T),
        ("exclude", T),
    ],
    short: &[],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: true,
};

static RESOLVE_PATH: Spec = Spec {
    long: &[
        ("path", Read),
        ("literalpath", Read),
        ("erroraction", T),
        ("ea", T),
        ("relative", N),
    ],
    short: &[],
    words: Words::Read,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: true,
};

static GET_LOCATION: Spec = Spec {
    long: &[],
    short: &[],
    words: Words::None,
    dashdash: DashDash::Refuse,
    single_dash_long: true,
};

static WRITE_OUTPUT: Spec = Spec {
    long: &[("noenumerate", N)],
    short: &[],
    words: Words::Text,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: true,
};

/// Select-Object, Measure-Object and Sort-Object: they shape what the pipeline hands
/// them and name no file.
static PIPELINE_SHAPERS: Spec = Spec {
    long: &[
        ("first", T),
        ("last", T),
        ("skip", T),
        ("skiplast", T),
        ("unique", N),
        ("index", T),
        ("property", T),
        ("expandproperty", T),
        ("excludeproperty", T),
        ("line", N),
        ("word", N),
        ("character", N),
        ("sum", N),
        ("average", N),
        ("maximum", N),
        ("minimum", N),
        ("ignorewhitespace", N),
        ("descending", N),
        ("top", T),
        ("bottom", T),
        ("casesensitive", N),
    ],
    short: &[],
    words: Words::Text,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: true,
};

static FORMAT_TABLE: Spec = Spec {
    long: &[
        ("property", T),
        ("autosize", N),
        ("wrap", N),
        ("hidetableheaders", N),
        ("groupby", T),
    ],
    short: &[],
    words: Words::Text,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: true,
};

/// `Set-Content` (D-144). Every word outside a parameter counts as a written path, the
/// text of `Set-Content a.txt 'text'` too: `a.txt,b.txt` arrives as two words as well.
/// shortcut: such a text that looks like a path outside asks; tell arrays from words in
/// the splitter if agents hit this.
static SET_CONTENT: Spec = Spec {
    long: &[
        ("path", Write),
        ("literalpath", Write),
        ("value", T),
        ("encoding", T),
        ("nonewline", N),
        ("force", N),
        ("erroraction", T),
        ("ea", T),
    ],
    short: &[],
    words: Words::Write,
    dashdash: DashDash::EndOfOptions,
    single_dash_long: true,
};

/// The table for `program` after its subcommand `sub` (the first word), if the command
/// is one of the built-in routine ones.
pub(super) fn spec(program: &str, sub: Option<&str>) -> Option<&'static Spec> {
    let spec = match (program, sub) {
        ("cargo", Some("test" | "nextest")) => &CARGO_TEST,
        ("cargo", Some("clippy")) => &CARGO_CLIPPY,
        ("cargo", Some("fmt")) => &CARGO_FMT,
        ("cargo", Some("build" | "check" | "doc")) => &CARGO_OTHER,
        ("npm" | "pnpm" | "yarn", Some("test" | "run")) => &NODE_SCRIPTS,
        ("go", Some("build" | "test" | "vet" | "fmt")) => &GO,
        ("ruff", Some("check" | "format")) => &RUFF,
        ("pytest", _) => &PYTEST,
        ("tsc", _) => &TSC,
        ("eslint", _) => &ESLINT,
        ("prettier", _) => &PRETTIER,
        ("make", _) => &MAKE,
        ("mypy", _) => &MYPY,
        ("rustfmt", _) => &RUSTFMT,
        ("which", _) => &WHICH,
        ("ls", _) => &LS,
        ("cat", _) => &CAT,
        ("head" | "tail", _) => &HEAD_TAIL,
        ("wc", _) => &WC,
        ("nl", _) => &NL,
        ("sort", _) => &SORT,
        ("uniq", _) => &UNIQ,
        ("cut", _) => &CUT,
        ("tr", _) => &TR,
        ("grep", _) => &GREP,
        ("rg", _) => &RG,
        ("mkdir", _) => &MKDIR,
        ("touch", _) => &TOUCH,
        ("cp", _) => &CP,
        ("mv", _) => &MV,
        ("rm", _) => &RM,
        ("pwd", _) => &PWD,
        ("Get-Content", _) => &GET_CONTENT,
        ("Get-ChildItem", _) => &GET_CHILDITEM,
        ("Select-String", _) => &SELECT_STRING,
        ("Test-Path", _) => &TEST_PATH,
        ("Resolve-Path", _) => &RESOLVE_PATH,
        ("Get-Location", _) => &GET_LOCATION,
        ("Write-Output", _) => &WRITE_OUTPUT,
        ("Select-Object" | "Measure-Object" | "Sort-Object", _) => &PIPELINE_SHAPERS,
        ("Format-Table", _) => &FORMAT_TABLE,
        ("Set-Content", _) => &SET_CONTENT,
        _ => return None,
    };
    Some(spec)
}

/// Whether the program's first word is a subcommand (consumed before the table).
pub(super) fn has_subcommand(program: &str) -> bool {
    matches!(program, "cargo" | "npm" | "pnpm" | "yarn" | "go" | "ruff")
}
