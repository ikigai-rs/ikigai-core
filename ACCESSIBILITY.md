# Accessibility

What `ikigai-core` emits that people read, the rules that output follows, how it is tested, and
how to report a barrier. It is a library: almost everything it writes reaches a person through a
host (a REPL, an HTTP door, an editor) that owns the page or terminal it lands on. It is not a
conformance claim. Adapted from the [ACCESSIBILITY.md
template](https://github.com/mgifford/ACCESSIBILITY.md) (MIT).

| Field | Value |
|---|---|
| Target | WCAG 2.2 Level AA, for any page that presents this output; this repository writes text and RDF, and three SVG figures in its design notes |
| Status | Evaluation in progress. No conformance claim. |
| Owner | the maintainers of this repository |
| Report a barrier | [a GitHub issue](https://github.com/ikigai-rs/ikigai-core/issues/new?labels=accessibility) with the `accessibility` label; anything security-sensitive through [private vulnerability reporting](https://github.com/ikigai-rs/ikigai-core/security/advisories/new) |
| Last reviewed | 2026-11-12 |

## What it emits that people read

- **Error messages**: the `Display` of `Error` (`crates/ikigai-core/src/error.rs`), which every
  host prints or serves, for example ``missing required argument `name` ``, ``invalid argument
  `as`: …``, `no endpoint resolved for urn:…`, `denied: …`, `not found: …`, `gone: …`, `gave up after 9 attempts over 120000 ms: …`, `loop: the request for urn:… came back to a host it had already passed, 2 hosts later. …`; and the
  `Display` of the smaller error types (`AliasRefusal` and `AliasParseError` in `alias.rs`,
  `DeclarationError` in `declare.rs`, `TemplateError` in `grammar.rs`, `CacheConfigError`,
  `ContentIdError`, `PrincipalError`, `DynamicRefusal`, and `IdempotencyKeyError` and
  `ReplayDecodeError` in `idempotency.rs`).
- **Undeclared-argument refusals** (ledger #5328): `undeclared_refusal` in `src/check.rs`, one
  sentence for an action that refuses undeclared arguments and for the listener, naming every
  undeclared argument (at most 12, then "and N more"), saying nothing was run, listing at most
  12 names the action takes, and giving the next step. A control character in a name is shown
  escaped (`\u{1b}`, `\n`), so a caller's name cannot color the terminal or split the line. `urn:kernel:validate` adds an `rdfs:comment` for each name it accepts
  without a declaration, naming who accepts it.
- **Undeclared-argument notes** (ledger #5329): under `Undeclared::Warn`, the trace note
  `undeclared = if_digst,priorty` (`UNDECLARED_NOTE`), the names comma-joined in name order, control characters escaped, which a
  host's tracer prints. `urn:kernel:explain arguments=…` adds one `undeclared` line to its text
  face. The line names the arguments and says, in words, whether the kernel would refuse, note
  or ignore them, or why it does not check them. A control character in a name is shown escaped
  on that line.
- **The chain as text** (the `Display` of `Scope`, `src/space.rs`): the trace's `scope` note
  (`SCOPE_NOTE`) and the `chain` line of `urn:kernel:explain` print the chain in the order it is
  consulted, space-separated, ending in the word `root` or `severed`. A corridor marked as
  crossing a mount (ledger #5659) is prefixed with `+` (`+urn:ctx:tenant:7 root`), so a
  marked chain and an unmarked one, two cache keys, never print alike. The mark is a plain
  character, not color, and an unmarked chain prints as before. The one key difference the
  line leaves out is the `Narrow` a level was found under (ledger #5674): a list of scopes, the
  host's authority, is not copied into every trace line, and the topology names it instead.
- **A narrowed space, as text** (ledger #5674): a refusal under a `Narrow` is the floor's
  usual `denied:` sentence, naming the scope the space was not given, with no new wording. The
  text face of `urn:kernel:explain` names such a member with the kind word `narrow`, and the
  topology's Turtle names it `ik:Narrow` with one `ik:narrowsTo` literal per scope, whose
  `rdfs:label` and `rdfs:comment` are in `vocabulary.ttl`. When the doors a contract IRI or a
  catalog action IRI names run under different scopes, `urn:kernel:validate` answers
  `` validate: `<action>` is ambiguous: doors with id `<id>` run under different scopes; name
  one by its match IRI: <match IRIs> `` (for a contract IRI, "doors that carry this contract"):
  one sentence that says what to do next and lists every choice as plain text.
- **Listener refusals**: `src/listener.rs` names values that must be inline, nonblank bodies, unsupported faces, and the bounds on listener requests. When a
  run deadline ends a waiting drain, the message is `timeout: the listener run's deadline passed`;
  an ordinary elapsed wait with no cuts answers `cuts 0` instead.
- **Validation messages**: each `Violation` of `urn:kernel:validate` (`src/check.rs`) carries a
  message that names the inputs it is about (for example, which of a group is required, and what
  was given).
- **The kernel's text faces**: the `text/plain` answers of `urn:kernel:aliases`, `cached`,
  `clock`, `grant`, `uncached`, `cut`, `threads`, `explain`, `listener` (a list of listener IRIs, or `cuts N`, `dropped N`, then one `cut {sequence} {thread}` line per cut, since 2026-12-06) and the dynamic space's status (`src/kernel_ops.rs`,
  `src/explain.rs`, `src/uncached.rs`, `src/dynamic.rs`): plain lines, some laid out as a
  label column and a value column.
- **A host's practices, as text**: the `text/plain` face of `ikigai_vocab::practices::to_text`
  (`crates/ikigai-vocab/src/practices.rs`, since 2026-11-28), which a host serves at
  `urn:host:practice`: a header line naming the version, then one line per statement in words,
  each ending with its check's result as a word (`Check: Pass, by scan, 2026-11-27: …`), and the
  `Display` of its `PracticeError` refusals.
- **Redirect answers**: the JSON body of `Representation::redirect` (`src/redirect.rs`),
  `{"status":303,"location":"…"}`, which a REPL shows as it is.
- **Vocabulary prose**: the `rdfs:label` and `rdfs:comment` text in
  `crates/ikigai-vocab/src/vocabulary.ttl` and `shapes.ttl`, published at
  <https://ikigai-rs.dev/ns> and read by people browsing the vocabulary.
- **Design figures**: three SVG pictures in `docs/design/img/`, shown in
  `docs/design/spaces-as-named-graphs.md`. They are documentation, not output of the crates.
- **A PDF walkthrough**, built on demand by `tools/walkthrough/generate.py` and never committed.

Not this repository's: the pages, terminal screens and colors a host draws around this text, and
the Turtle, HTML or JSON faces other modules render from the kernel's descriptions.

## The rules that output follows

These are contribution rules. The results below distinguish tested behavior from checks
that remain blocked:

- An error names what it is about: a missing or invalid argument by its name, an unresolved
  target and a depth refusal by the IRI, a retry that gave up by its attempts and its time in
  milliseconds (since 2026-11-10), a loop refusal by the target, the number of hosts it passed
  and, where the caller may list it, the mount to change (since 2027-01-01, ledger #5606). The
  first words say the kind of failure in words (`denied:`, `not found:`, `gone:`, `conflict:`,
  `timeout:`, `refused:`, `gave up`, `loop:`), never a code alone.
- A loop refusal says in whole words what happened and what to change: the request came back
  to a host it had already passed, a mount sends it round, which mount to change when the caller
  may know it (or "a mount on a host this request passed" when not), and that each mount stays as
  it is until someone does. It says `1 host`, not `1 hosts`. Its meaning is never in the 508
  status or the `looped` kind word alone.
- A kernel operation asked for a face it does not serve refuses with a sentence that names the
  face it was asked for, the operation, and the faces it does serve.
- Keep built-in messages and `text/plain` faces readable without color, terminal escapes or
  rendered markup. JSON and Turtle faces remain structured data; endpoint-supplied text can
  contain arbitrary content.
- What this repository writes uses American spelling.
- Each design figure is `role="img"` with a `<title>` and a `<desc>` that states what the picture
  shows, and every label in it is real `<text>`.

## How it is tested

Every named check has a result: Pass, Fail or Blocked, with evidence. A Pass covers only
its stated scope, not overall accessibility. The checks below were run or reviewed on
2026-11-12 against main commit
[`af918379af14be3361402c9994b753a4843b2adf`](https://github.com/ikigai-rs/ikigai-core/commit/af918379af14be3361402c9994b753a4843b2adf),
before this documentation update. Rust commands used cargo 1.99.1 and rustc 1.99.1;
Python commands used Python 3.13.18. CI repeats the Rust tests and walkthrough anchor
check through `.github/workflows/ci.yml`; the SVG inspection and source reviews are manual
and are not repeated by CI. Once historical, a review that CI does not repeat is Blocked
until rerun, with its original date retained.

| Check | Result | Evidence |
|---|---|---|
| Unsupported-face refusals name the input, requested face, operation and supported faces | Pass | `cargo test --workspace --all-features --test kernel_faces --test american_spelling --test failure_faces --test failure_class_vectors`: `crates/ikigai-core/tests/kernel_faces.rs`, five tests passed, including `single_face_operations_refuse_unsupported_as` and `two_face_operations_refuse_unsupported_as`. Checks the listed kernel operations, not every endpoint's messages. |
| Error display examples | Pass | `cargo test -p ikigai-core --all-features --doc`: 192 doctests passed, including the displayed text for `Error::Gone`, `Conflict`, `RetryAfter`, `OverBudget`, `Refused` and `GaveUp` in `crates/ikigai-core/src/error.rs`. Exact strings, not comprehension or spoken output. |
| Failure-face sentences and shared display vectors | Pass | The combined Rust command above: `crates/ikigai-vocab/tests/failure_faces.rs` (seven passed) checks give-up attempts, elapsed milliseconds and singular `1 attempt`; `failure_class_vectors.rs` (five passed, one regeneration test intentionally ignored) recomputes the display vectors in `tests/vectors/failure_class_vectors.json`. Does not cover every possible error detail. |
| American spelling in the test's scanned files | Pass | The combined Rust command above: `crates/ikigai-core/tests/american_spelling.rs`, two tests passed. A denylist scans Markdown under `docs/` and `crates/`, root `README.md`, Rust under `crates/`, and `vocabulary.ttl`; it excludes marked quotes and its own source. It does not scan this file or `shapes.ttl`, or prove all prose uses American spelling. |
| Practice text face: one line per statement, results as words, no escapes or markup | Pass | `cargo test -p ikigai-vocab --all-features --test practice_faces` (2026-11-28, cargo 1.99.1): 14 tests passed, including `the_text_face_is_one_line_per_statement_in_words` (the exact lines), `results_are_words_with_no_escape_or_markup` (each line holds `Check: Pass`, `Fail` or `Blocked`; no `ik:` code, control character or markup character) and `host_text_with_a_terminal_escape_or_line_break_is_refused`. Checks the strings, not how a reader hears or understands them; CI repeats it. |
| All other error types, validation messages and kernel text faces: clarity, plain text and no color-only meaning | Blocked | No comprehensive audit of the remaining `Display` implementations, `src/check.rs`, `src/kernel_ops.rs`, `src/explain.rs`, `src/uncached.rs` or `src/dynamic.rs` was run for this update. The selected string tests above do not establish these broader rules. |
| Redirect body explains its numeric status | Fail | Source review of `crates/ikigai-core/src/redirect.rs`: the JSON body contains `status: 303` and `location`, without words explaining 303. No host rendering was evaluated. |
| SVG role, text alternative elements and text labels | Pass | Python `xml.etree.ElementTree` inspection of all three `docs/design/img/*.svg` files asserted `role="img"` and nonempty `title`, `desc` and `text` elements. Source inspection confirms labels are SVG text. Does not verify alternative quality, browser exposure or reading order. |
| SVG explicit title/description association and language | Fail | The same XML inspection found no root `aria-labelledby` or `lang` attribute in any of the three figures; source review also found no `xml:lang`. This is a markup finding, not a browser or WCAG conformance verdict. |
| SVG contrast in light and dark hosts | Blocked | No contrast measurement or rendered light/dark evaluation was run. Source review finds fixed light colors on transparent backgrounds; browser and host backgrounds were not evaluated. |
| Walkthrough annotation anchors | Pass | `python3.13 tools/walkthrough/generate.py --check`: 42 anchors across 17 files resolved. CI runs the same script with Python 3.12. It checks source references only, not PDF accessibility or rendering. |
| Walkthrough generator language, tagging and code size | Fail | Source review of `tools/walkthrough/generate.py`: no document language or tagging is configured; code uses 7.2-point type. The generator does set the document title to `ikigai code walkthrough`. No PDF was built or inspected. |
| Generated PDF accessibility and reading order | Blocked | No PDF was generated for this update; no PDF accessibility checker or reader session was available. The anchor check cannot assess tags, language, contrast, zoom or reading order in an artifact. |
| Vocabulary prose and documentation comprehension | Blocked | No reader evaluation of the documentation, `vocabulary.ttl` or `shapes.ttl` was run; spelling and string assertions are not comprehension checks. |
| Browser rendering, zoom and reflow | Blocked | No browser evaluation of the documentation, figures or a host presenting kernel output was run. This library has no standalone page or terminal interface to evaluate in isolation. |
| Manual keyboard | Blocked | No person performed a keyboard pass in a host presenting this output; no interactive host session was available for this update. |
| Automated accessibility checker | Blocked | No axe, browser accessibility checker or PDF accessibility checker was run; no rendered host or PDF evaluation was configured. |
| Screen reader | Blocked | No screen reader was used on this output; no screen reader session was available for this update. |
| Screen magnifier | Blocked | No screen magnifier was used on this output; no magnifier session was available for this update. |
| Speech input | Blocked | No speech-input software was used on this output; no speech-input session was available for this update. |
| Switch access | Blocked | No switch-access software was used on this output; no switch-access session was available for this update. |
| Braille display | Blocked | No braille display was used on this output; no braille display was available for this update. |

## Known limitations

Source limitations reviewed on 2026-11-12; these are not assistive-technology findings:

- `Error::Endpoint` displays as `endpoint error: …` with whatever text the endpoint gave; it names
  no endpoint or target unless that text does, and most errors say what went wrong but not what
  to do next.
- Messages wrap argument names in backticks (`` `name` ``), Markdown punctuation that a screen
  reader may read aloud in a plain-text face.
- A redirect answer's body states its status as a number alone, with no words for what 303 means.
- The design figures use fixed light colors on a transparent background with no dark-scheme
  variant, so on a dark page the text drawn outside a box may lose contrast; their contrast has
  not been measured. Their root `<svg>` does not reference the `<title>` and `<desc>` with
  `aria-labelledby`, and states no language.
- The walkthrough generator sets a document title, but configures no document language or
  tagging, and sets code in 7.2-point type. The generated artifact has not been evaluated.

## Contributing

Read this file before changing any output listed above: an error message, a kernel text face, the
vocabulary's prose or a figure. Keep meaning in words, name the input a message is about, and say
in the pull request what was tested and what was not. Include a `Check | Result | Evidence`
table in its Accessibility section, using Pass, Fail or Blocked for each check, with the test
or command and tool version, or the reason it could not run. Keep unrun checks as Blocked,
including assistive technologies nobody used. Record a historical check that CI does not
repeat as Blocked with its date until it is rerun.

## Reporting a barrier

[Open an issue](https://github.com/ikigai-rs/ikigai-core/issues/new?labels=accessibility) with the
`accessibility` label (the link sets it when GitHub lets you add labels; otherwise a maintainer
adds it): what you were doing, what happened, and your terminal or browser and any assistive
technology, if you are comfortable sharing them. Anything security-sensitive goes through
[private vulnerability reporting](https://github.com/ikigai-rs/ikigai-core/security/advisories/new).
**We acknowledge a report within 7 days**, and promise nothing further.

## Change history

| Date | Change |
|---|---|
| 2026-10-31 | First version. |
| 2026-11-12 | Record checks as Pass, Fail or Blocked with scope and evidence; rerun text tests and anchor checks on main, inspect SVG structure, and correct the PDF title limitation. |
| 2026-11-28 | List the practice text face of `ikigai_vocab::practices` and record its test (ledger #4562). |
| 2026-12-31 | Document when an endpoint can cache a count or size refusal (ledger #5677). Runtime error text is unchanged. Documentation comprehension and assistive technology checks remain blocked. |
| 2026-12-31 | List the chain as text, and the `+` that marks a corridor that crosses a mount in the trace's scope note and in `explain` (ledger #5659). |
| 2027-01-01 | List the loop refusal `Error::Looped` (ledger #5606): its sentence in both forms, the `loop:` first word, `1 host` in the singular, and the `ik:hostsPassed` prose. Its exact text is tested (`crates/ikigai-core/tests/mount_path.rs`, `the_loop_refusal_reads_as_the_note_drafted_it`, and the shared vectors). Comprehension and assistive technology checks remain blocked. |
| 2027-01-01 | List the narrowed space: its refusal is the floor's sentence, `explain`'s kind word `narrow`, and the `ik:Narrow` and `ik:narrowsTo` prose (ledger #5674). Second round: the `validate` ambiguity sentence for doors that narrow differently, and the corrected `ik:Narrow` comment for an empty list. Third round: no new text; the chain line is stated not to name a level's narrowing. |
