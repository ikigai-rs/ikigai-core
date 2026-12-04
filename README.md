# ikigai-core

**ikigai** is a resource-resolution kernel: you address information by identity and
resolve it through composable address spaces, with content-addressed caching so a
result is computed once and reused. Most requests are satisfied by deterministic
resolution; a language model is one optional, last-resort resolver — not the default.

**New here? Start with [The ikigai Book](https://ikigai-rs.github.io/ikigai-tutorial/)** —
the tutorial: resolution, your first endpoint, self-description, modules, and a kernel
behind a socket. Every code block in it is compiled against the published crates.

This repository is the core, dependency-light layer — no network transports, and it
compiles to WebAssembly. The CLI and its transports live in
[`ikigai-cli`](https://github.com/ikigai-rs/ikigai-cli).

## Crates
| crate | role |
|-------|------|
| `ikigai-core`  | identity, representations, resolution, caching, capabilities |
| `ikigai-vocab` | self-description vocabulary |

That is the whole workspace: the kernel and the vocabulary it describes itself with.
Every module crate that once lived here has moved to its own repo — capability-gated
file behavior to [`ikigai-fs`](https://github.com/ikigai-rs/ikigai-fs) (published;
native `std::fs` + browser `localStorage`), SHACL validation to
[`ikigai-shacl`](https://github.com/ikigai-rs/ikigai-shacl), and the persistent RDF
store to [`ikigai-store`](https://github.com/ikigai-rs/ikigai-store) (since 2026-09-13,
with its history carried across), which now has its durable RocksDB-backed backend and
is published on its own cadence. Each is a separate dependency you add when you want
it; none of them is pulled in by depending on the kernel.

⚠ This table is a claim about the workspace that nothing checks — `ikigai-shacl` sat in
it for roughly two months after that crate had already moved out. Diff it against
`crates/*` when you touch either.

## Status

Pre-1.0 and in active use. It is published on
[crates.io](https://crates.io/crates/ikigai-core), the ecosystem's published modules depend
on it, and the kernel's shape — resources, the five verbs, representations, transreptors,
dependency-tracked invalidation, capabilities — has been stable for months. (This section deliberately names
no version or dependent count: the last ones written here went stale within weeks. The
crates.io page has both.)

What that does **not** promise is a frozen API. Under Cargo's 0.x rules the second number is
the breaking one, so this line moves when a type does, and it is past 0.1.100. Recent
examples of the kind of change to expect: a public struct gaining a field (which broke a
published consumer once — the reason `Resolved` is now built rather than constructed), and
async endpoints gaining a flat authoring form. Pin an exact minimum and read the release notes
rather than tracking `0.1`.

Breaking here is not only about types. The version also moves when what an unchanged call
*does* changes: 0.1.49 made the kernel enforce the capabilities an endpoint declares, before
dispatch and before the cache, so a caller that had been relying on a declared-but-unchecked
scope compiled exactly as before and started being refused at runtime. A change like that
cannot be caught by `cargo build`, which is the other reason to read the release notes. 0.3.0
did the same to the content store: an invocation now reads held content only as the principal
who delivered it, or as root, so a door that holds a caller's content has to move to `put_for`
or `put_replay_for` under a capability that names the caller
([what to change](crates/ikigai-core/README.md#held-content)).

Where the edges still are, so nobody discovers them by surprise: a module cannot issue a
sub-request under authority it holds rather than its caller's, capability scopes match by
prefix but not infix, and the cache is bounded by policy rather than by an accounting of
memory. Each is written up in the repository's design notes.

## Terms
Golden threads, dependencies, dependency sets and cuts mean distinct things in these docs and
comments: [docs/glossary.md](docs/glossary.md) defines each and names the code that carries it.

## Accessibility
What this repository emits that people read (error messages, the kernel's text faces, the
vocabulary's prose), the rules that output follows and how to report a barrier are in
[ACCESSIBILITY.md](ACCESSIBILITY.md).

## License
Licensed under either of MIT or Apache-2.0 at your option. See `LICENSE-MIT`,
`LICENSE-APACHE`, and `NOTICE`. See also `ACKNOWLEDGEMENTS.md`.
