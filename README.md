# wasm-markdown

CommonMark to a standalone HTML page, compiled to WebAssembly.

Part of [LibrePaper](https://github.com/LibrePaper). The module is what a
LibrePaper editor previews a markdown document with, and it is the same code
that renders the page a document is stored as — preview and stored page come
out of one implementation, so they cannot disagree.

The build is about 390 KB, which matters: it travels with the editor shell and
is fetched by everyone who opens a document.

## What it renders

CommonMark plus the GitHub extensions — tables, strikethrough, task lists,
autolinks, footnotes — with smart quotes and dashes, and stable heading ids so
links can point into a document. Raw HTML in the source is kept: a rendered
document is served on its own origin and framed, so the author's HTML is no
more dangerous than the markdown around it. Task items carry `task` plus a state
class on the `<li>`: `task-todo` for `[ ]`, `task-doing` for `[/]`, `task-done`
for `[x]` or `[X]`, and `task-cancelled` for `[-]`.

The stored page also says which lines of the source each block came from:
`data-sourcepos="L:C-L:C"` on block elements, in the lines of the file the
author wrote (for Quarto, of the `.qmd`, not its draft). Columns are approximate
in Quarto. The editor's blocks (`compile_blocks`) do not carry it.

Math between dollars — `$x^*$` in a sentence, `$$…$$` on its own lines — is
kept as TeX, escaped inside a span tagged `data-math-style="inline"` or
`"display"`, and not parsed as markdown: the stars are not emphasis and the
`\\` in an aligned block is not a line break. Typesetting is the host's. It
knows where its KaTeX lives and this module does not, so the LibrePaper reader
renders those spans after painting the page. A dollar with a number after it
is still money.

The page it produces is self-contained: styles inline, no webfonts, no
scripts, nothing to fetch. A published document has to stand on its own.

## Building

```sh
rustup target add wasm32-unknown-unknown   # once
make build                                 # -> dist/markdown.wasm
make test                                  # the renderer's tests, natively
```

Nothing but cargo is needed. There is no bindgen step.

## Serving it

`make compress` writes `dist/markdown.wasm.br` and `dist/markdown.wasm.gz`
beside the module. A module is compressed once and fetched many times, so
doing it here beats doing it per request at whatever quality a server can
afford inside one:

| | Size | Saving |
| --- | ---: | ---: |
| raw | 391 KiB | |
| brotli, q11 | **106 KiB** | 73.0% |
| gzip, level 9 | 131 KiB | 66.4% |

Brotli quality 11 with a 16 MB window (`lgwin` 24) is the most the format
allows a browser to decode — above 24 is brotli's large-window extension, which
no browser implements. Compressing this module takes about half a second.

Serve the precompressed file with `Content-Encoding: br`, `Vary:
Accept-Encoding`, and — this is the one that bites —
`Content-Type: application/wasm`. `WebAssembly.instantiateStreaming` rejects
anything else, and the content type describes the module, not the encoding it
arrived in.

The compression step is the only thing in this repository that needs node. It
uses `node:zlib`, so there is nothing to install, and a build without node
still produces the module.

## The interface

Plain WebAssembly exports over linear memory rather than wasm-bindgen, so the
loader on the other side is a few lines of JavaScript and no CLI version has to
match a crate version. The caller allocates, writes UTF-8 into the module's
memory, calls, and reads the result back out.

| Export | What it does |
| --- | --- |
| `alloc` / `dealloc` | reserve and release memory for arguments |
| `compile(source, title)` | render; returns the length of the result |
| `output_ptr` / `ok` / `output_kind` | where the result is, whether it is a document, and its format (1 = HTML) |
| `diagnostics` / `diagnostics_ptr` | what the compiler had to say, as JSON — `[]` for Markdown, which cannot fail; warnings for Quarto |
| `draft(source, for_pandoc)` | the Markdown draft of a source and its line map, as JSON |
| `compile_blocks(source)` | the document's top-level blocks as HTML with their source lines, as JSON |
| `provenance_probe(request)` | takes `{main, texts, title, capture}` as JSON, returns `{html, emissions}`: the page `compile` gives, and for each piece of its text the file and UTF-8 byte range it came from. For editing the source through the page |
| `failure_page(title)` | the diagnostics dressed as a document |
| `title_of(source)` | the first level-one heading |
| `add_file` / `clear_files` / `set_main` | the file map a document is compiled against |
| `set_asset_url(path, url)` | where a figure actually lives, for image rewriting |
| `set_today(y, m, d)` | accepted and ignored; markdown has no dates |
| `word_diff(old, new)` | the shared word-level diff, as JSON |

`set_today` and the file map are here because one loader drives every LibrePaper
renderer without first asking which it has. Whether an export does anything is
the module's business, not the host's.

See `src/abi.rs`, which documents the convention in full.

## Quarto

When the main file named by `set_main` ends in `.qmd`, `compile`, `draft` and
`compile_blocks` read the source as Quarto; anything else is Markdown exactly
as before. Quarto is a dialect of this renderer, not a second one: the source
is first turned into a Markdown *draft* (`src/quarto/`), and comrak renders
that. Nothing is executed. The draft has

- the front matter as a title block (title, authors, date, abstract);
- each executable cell shown verbatim, or, when the host passes the output of
  a run, as its code followed by that output;
- `:::` divs, at any depth, as `<div id class>` elements around their
  rendered Markdown (markup vocabulary in `docs/quarto-markup.md`), and
  shortcodes other than `include` shown verbatim;
- `{{< include >}}` expanded from the files added with `add_file`;
- `@fig-`, `@tbl-`, `@sec-`, `@eq-` and `@lst-` references turned into
  numbered links, and `[text]{#id}` into a span.

The host may add `.librepaper/quarto.json` with `outputs` (each `{line, html,
stale}`, `line` being the 1-based line of the cell's opening fence), a `note`,
and the interface `strings` the draft prints. The host decides which saved
result belongs to which cell; this module only places what it is given.
Diagnostics carry a message key (`quarto_yaml_unfinished`, ...) with its
arguments in `hints` as `name=value`, for the host to translate.

`draft` answers `{"markdown", "line_map"}`: the draft and, per draft line, the
1-based source line it came from, or `null` for a generated line. With
`for_pandoc` the draft keeps the original front matter and has no title block.

`compile_blocks` answers `{"blocks": [{"from_line", "to_line", "html"}]}`, for
Markdown and Quarto alike: the top-level blocks in order, each rendered in the
context of the whole document, so footnote numbers, heading ids and
cross-reference numbers are the page's own. Generated content folds into the
block it comes from (the title block into the front matter, a cell's output
into the cell). The footnotes section, front matter and HTML comments are not
blocks. The page is rendered once with a marker between the top-level nodes
and cut at the markers.

## Keeping in step

The page template, the diagnostics type, the word diff and the WebAssembly
interface come from
[wasm-helpers](https://github.com/LibrePaper/wasm-helpers),
whose version is the interface's version: if a host has to be called
differently, that crate changes and this one fails to compile until it is
rebuilt.

It is pinned by git tag, in `Cargo.toml` and in the lockfile, and never by
path. Working on both at once means pushing and tagging the change there,
then moving the tag here and running `cargo update -p wasm-helpers`. A path
patch in `.cargo/config.toml` would be quicker, but cargo writes a patch
into `Cargo.lock`, and a lockfile written that way does not build with
`--locked` on any other machine. CI builds with `--locked` so that one
cannot be committed by accident.

The word diff and the three-way merge live in that crate too, because the
editor's history panel asks this module for the same diff the application
computes natively, and both link the one copy.

## Licence

MIT. See [LICENSE](LICENSE).

Its one dependency, [comrak](https://github.com/kivikakk/comrak), carries its
own licence.
