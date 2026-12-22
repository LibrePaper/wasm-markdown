//! Markdown, rendered to the page a document is stored as.
//!
//! Rendering at publish time rather than per request keeps one thing true that
//! everything else depends on: a document is HTML, addressed by the hash of the
//! bytes actually served. The reader anchors comments into those bytes, so they
//! must not change underneath a comment.

use std::fmt::Write;

use comrak::html::{render_sourcepos, Context};
use comrak::nodes::{AstNode, NodeTaskItem, NodeValue};
use comrak::options::{Extension, Parse, Render};
use comrak::{Arena, Options};

use crate::page;

/// The one markdown configuration this project has: the command line, the
/// server and the browser build all render through it, so a document reads the
/// same whichever of them produced it. It does not write source positions: the
/// stored page turns those on with [`with_source_positions`], and the blocks the
/// editor shows are rendered without them.
pub fn options() -> Options<'static> {
    let extension = Extension {
        table: true,
        strikethrough: true,
        tasklist: true,
        autolink: true,
        footnotes: true,
        // `$…$` and `$$…$$` become opaque math, carried as TeX in a tagged
        // span rather than parsed as markdown: `x^*` and `y^*` in one sentence
        // are not emphasis, and `\\` in an aligned block is not a line break.
        // Typesetting is the host's: it knows where its KaTeX lives, and
        // this module does not. A dollar with a number after it is still money.
        math_dollars: true,
        // Stable anchors for links into the document.
        header_id_prefix: Some(String::new()),
        front_matter_delimiter: Some("---".to_string()),
        ..Extension::default()
    };
    // Quotes and dashes, the way a typographer sets them.
    let parse = Parse {
        smart: true,
        ..Parse::default()
    };
    // The document is served on its own origin and framed; raw HTML in the
    // source is the author's own, and no more dangerous than the markdown
    // around it.
    let render = Render {
        r#unsafe: true,
        ..Render::default()
    };
    Options {
        extension,
        parse,
        render,
    }
}

/// The options for a Quarto draft: the markdown configuration plus Pandoc's
/// extras. Plain Markdown never gets these, so its output stays as it was.
/// `^[note]` is an inline footnote, `^x^` and `~x~` are super- and subscript
/// (a double `~~` is still strikethrough), and a term line followed by
/// `: definition` is a definition list.
pub fn quarto_options() -> Options<'static> {
    let mut options = options();
    options.extension.inline_footnotes = true;
    options.extension.description_lists = true;
    options.extension.superscript = true;
    options.extension.subscript = true;
    options
}

/// The same options with `data-sourcepos` on every block, so the reader can tell
/// which lines of the source file a selection came from. Only the stored page
/// asks for them: they are positions in the file, not part of the markdown.
pub fn with_source_positions(mut options: Options<'static>) -> Options<'static> {
    options.render.sourcepos = true;
    options
}

/// Says whether a filename is one this renders.
pub fn is_markdown(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

/// The first level-one heading, which is the obvious title when none was
/// given.
pub fn title_of(source: &str) -> String {
    page::first_heading(source, '#')
}

/// Renders a markdown source to body HTML, with no page around it.
pub fn render_body(source: &str) -> String {
    to_html(source, &options())
}

/// Comrak only knows the boxes `[ ]`, `[x]` and `[X]`. The in-progress and
/// cancelled marks `[/]` and `[-]` are read here, once the tree is parsed, and
/// turned into task items. Only an item that looks like a task qualifies: a
/// list item whose first paragraph opens with the box, followed by a space or
/// the end of the line, so `[/]no space` stays literal text.
pub(crate) fn promote_tasks<'a>(root: &'a AstNode<'a>) {
    observed_tasks(root, |_, _| {});
}

fn observed_tasks<'a>(root: &'a AstNode<'a>, mut removed: impl FnMut(&'a AstNode<'a>, &str)) {
    // Collect first: the edits below touch the same nodes the walk visits.
    let items: Vec<&'a AstNode<'a>> = root
        .descendants()
        .filter(|n| matches!(n.data().value, NodeValue::Item(_)))
        .collect();
    for item in items {
        let Some(parent) = item.parent() else {
            continue;
        };
        if !matches!(parent.data().value, NodeValue::List(_)) {
            continue;
        }
        let Some(paragraph) = item.first_child() else {
            continue;
        };
        if !matches!(paragraph.data().value, NodeValue::Paragraph) {
            continue;
        }
        let Some(first) = paragraph.first_child() else {
            continue;
        };
        let text = match &first.data().value {
            NodeValue::Text(text) => text.to_string(),
            _ => continue,
        };
        let symbol = match text.get(..3) {
            Some("[/]") => '/',
            Some("[-]") => '-',
            _ => continue,
        };
        let rest = &text[3..];
        let spaced = matches!(rest.as_bytes().first(), Some(b' ' | b'\t'));
        let at_line_end = match first.next_sibling() {
            None => true,
            Some(next) => matches!(
                next.data().value,
                NodeValue::SoftBreak | NodeValue::LineBreak
            ),
        };
        if !(spaced || (rest.is_empty() && at_line_end)) {
            continue;
        }
        let rest = rest.trim_start_matches([' ', '\t']).to_string();
        removed(first, &text[..text.len() - rest.len()]);
        if let NodeValue::Text(ref mut text) = first.data_mut().value {
            *text = rest.into();
        }
        let sourcepos = item.data().sourcepos;
        item.data_mut().value = NodeValue::TaskItem(NodeTaskItem {
            symbol: Some(symbol),
            symbol_sourcepos: sourcepos,
        });
        if let NodeValue::List(ref mut list) = parent.data_mut().value {
            list.is_task_list = true;
        }
    }
}

// Renders a task item as a checkbox inside its `<li>`, with a class for its
// state. Comrak's own rendering writes the checkbox and no state, so this
// replaces it for every item; the state class is what a stylesheet shows.
comrak::create_formatter!(TaskFormatter<Observer>, {
    NodeValue::Text(_) | NodeValue::Code(_) => |context, node, entering| {
        let before = context.user.as_ref().map(|obs| obs.bytes.get());
        let rendered = comrak::html::format_node_default(context, node, entering)?;
        if entering {
            if let (Some(obs), Some(lo)) = (&mut context.user, before) {
                let hi = obs.bytes.get();
                if lo < hi {
                    let (text, code) = match &node.data().value {
                        NodeValue::Text(text) => (text.to_string(), false),
                        NodeValue::Code(c) if c.num_backticks == 1 => (c.literal.clone(), true),
                        _ => return Ok(rendered),
                    };
                    obs.events.push(Emission {
                        html: [lo, hi],
                        text, code,
                        pos: obs.positions[&(node as *const _ as usize)],
                        removed: obs.removed.remove(&(node as *const _ as usize)),
                    });
                }
            }
        }
        return Ok(rendered);
    },
    NodeValue::TaskItem(ref nti) => |context, node, entering| {
        task_item(context, node, entering, nti)?;
    },
});

// The source position goes where comrak puts it: on the `<li>` of an item in a
// list, and on the checkbox otherwise.
fn task_item<'a>(
    context: &mut Context<Observer>,
    node: &'a AstNode<'a>,
    entering: bool,
    nti: &NodeTaskItem,
) -> std::fmt::Result {
    let write_li = node
        .parent()
        .is_some_and(|p| matches!(p.data().value, NodeValue::List(_)));
    if entering {
        context.cr()?;
        if write_li {
            context.write_str("<li class=\"task task-")?;
            context.write_str(task_state(nti.symbol))?;
            context.write_str("\"")?;
            render_sourcepos(context, node)?;
            context.write_str(">")?;
        }
        context.write_str("<input type=\"checkbox\"")?;
        if !write_li {
            render_sourcepos(context, node)?;
        }
        if task_state(nti.symbol) == "done" {
            context.write_str(" checked=\"\"")?;
        }
        context.write_str(" disabled=\"\" /> ")?;
    } else if write_li {
        context.write_str("</li>")?;
        context.lf()?;
    }
    Ok(())
}

/// The state a box names: `[ ]` is to do, `[/]` is under way, `[-]` is given
/// up on, and `[x]` (or anything else comrak took as a box) is done.
fn task_state(symbol: Option<char>) -> &'static str {
    match symbol {
        None => "todo",
        Some('/') => "doing",
        Some('-') => "cancelled",
        Some(_) => "done",
    }
}

/// Formats a parsed tree as HTML, with task items as this module writes them.
pub fn format_html<'a>(
    root: &'a AstNode<'a>,
    options: &Options,
    out: &mut String,
) -> std::fmt::Result {
    TaskFormatter::format_document(root, options, out, None).map(|_| ())
}

/// Renders a markdown source to body HTML through the task-aware path: parse,
/// promote the `[/]` and `[-]` items, then format.
pub fn to_html(source: &str, options: &Options) -> String {
    to_html_of(source, options, None)
}

/// As [`to_html`]. With a Quarto draft, the parsed tree is first put on the
/// source's own lines, so its source positions name the file, not the draft.
pub(crate) fn to_html_of(
    source: &str,
    options: &Options,
    draft: Option<&crate::quarto::Draft>,
) -> String {
    let arena = Arena::new();
    let root = comrak::parse_document(&arena, source, options);
    promote_tasks(root);
    if let Some(draft) = draft {
        crate::quarto::source_positions(root, draft);
    }
    let mut html = String::new();
    // Writing to a String cannot fail.
    let _ = format_html(root, options, &mut html);
    html
}

/// Where an image in the document actually lives. A markdown document names
/// its figures by path -- `![](fig/one.png)` -- and a path means nothing to a
/// browser showing a page that was never written to a disk. The host is the
/// only thing that knows where those bytes ended up, so it answers.
///
/// Typst needs none of this: it reads a figure through the same file map it
/// reads an import through and embeds it in the PDF. Markdown's images are
/// HTML that comrak has already produced, so the rewriting happens after it
/// rather than inside it.
pub type Resolve<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Nothing beside the document, which is what a one-file markdown source has
/// always compiled against.
pub fn no_assets(_: &str) -> Option<String> {
    None
}

/// Turns a markdown source into the standalone HTML page a document is stored
/// as.
pub fn render(source: &str, title: &str) -> String {
    render_with(source, title, &no_assets)
}

/// The same, with somewhere for the figures to come from.
pub fn render_with(source: &str, title: &str, assets: Resolve) -> String {
    let html = to_html(source, &with_source_positions(options()));
    let body = rewrite_images(&html, assets);
    page::page(title, "", &body)
}

/// The same for a Quarto draft, with the Quarto options. The draft's positions
/// are mapped back to the source's lines before the page is written.
fn render_quarto_with(draft: &crate::quarto::Draft, title: &str, assets: Resolve) -> String {
    let options = with_source_positions(quarto_options());
    let html = to_html_of(&draft.markdown, &options, Some(draft));
    let body = rewrite_images(&colwidths(&html), assets);
    page::page(title, "", &body)
}

/// Turns the draft's `<!-- lp-colwidths A B -->` markers into a `<colgroup>`
/// in the table that follows each. After a bar the marker may name classes for
/// the table: `<!-- lp-colwidths 30.00 70.00 | table-striped -->`. A marker
/// with no table after it is dropped.
pub(crate) fn colwidths(html: &str) -> String {
    observed_colwidths(html, |_, _, _| {})
}

fn observed_colwidths(html: &str, mut edit: impl FnMut(usize, usize, usize)) -> String {
    const OPEN: &str = "<!-- lp-colwidths ";
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(OPEN) {
        let start = html.len() - rest.len() + at;
        out.push_str(&rest[..at]);
        let after = &rest[at + OPEN.len()..];
        let Some(close) = after.find("-->") else {
            rest = &rest[at..];
            break;
        };
        let (widths, classes) = after[..close]
            .split_once('|')
            .unwrap_or((&after[..close], ""));
        let cols: String = widths
            .split_whitespace()
            .map(|w| format!("<col style=\"width:{w}%\">"))
            .collect();
        let classes: Vec<&str> = classes.split_whitespace().collect();
        let class = if classes.is_empty() {
            String::new()
        } else {
            format!(" class=\"{}\"", classes.join(" "))
        };
        let group = if cols.is_empty() {
            String::new()
        } else {
            format!("<colgroup>{cols}</colgroup>")
        };
        rest = &after[close + 3..];
        let tail = rest.trim_start();
        // The table's own tag, which on a page carries `data-sourcepos`: that
        // stays after the class, and the group goes after the tag.
        if let Some(table) = tail.strip_prefix("<table") {
            if let Some(end) = table.find('>') {
                let attributes = &table[..end];
                if attributes.is_empty() || attributes.starts_with(' ') {
                    out.push_str(&format!("<table{class}{attributes}>{group}"));
                    rest = &table[end + 1..];
                }
            }
        }
        edit(start, html.len() - rest.len(), out.len());
    }
    out.push_str(rest);
    out
}

/// Points every relative `src` at what the host says is there, and leaves
/// everything else alone: an absolute URL is the author's own and a data URL
/// is already the bytes. A path the host has nothing for is left as written,
/// so a figure that has not arrived yet is a broken image rather than a
/// rewritten one pointing nowhere.
pub fn rewrite_images(html: &str, assets: Resolve) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find("src=\"") {
        let (before, after) = rest.split_at(at + 5);
        out.push_str(before);
        let Some(end) = after.find('"') else {
            rest = after;
            break;
        };
        let (path, tail) = after.split_at(end);
        // Comrak escapes what it writes into an attribute, so the path here is
        // HTML-escaped. The few entities a path can carry are undone before it
        // is compared with the names the document knows.
        let decoded = path
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'");
        let external = decoded.contains("://")
            || decoded.starts_with("data:")
            || decoded.starts_with("blob:")
            || decoded.starts_with('/')
            || decoded.starts_with('#');
        // Comrak percent-encodes a markdown image destination before this
        // function ever sees it -- `fig/my plot.png` arrives as
        // `fig/my%20plot.png` -- but the document's asset map is keyed by the
        // actual filename on disk. Only the path component is decoded, and
        // only for a destination this function is about to hand to the
        // resolver: a query or fragment is not part of a filename and stays
        // as written, and a destination that fails to decode as UTF-8 is
        // looked up by its raw, still-encoded spelling rather than dropped.
        let lookup = if external {
            decoded.clone()
        } else {
            let (path_only, _query_or_fragment) = split_path_query_fragment(&decoded);
            percent_decode_path(path_only)
        };
        match (external, assets(&lookup)) {
            (false, Some(url)) => out.push_str(&crate::page::escape(&url)),
            _ => out.push_str(path),
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Splits a URL-shaped string at its first `?` or `#`, so the path can be
/// decoded without touching a query string or fragment that happens to
/// follow it.
fn split_path_query_fragment(s: &str) -> (&str, &str) {
    match s.find(['?', '#']) {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    }
}

/// A small, dependency-free percent-decoder for the path component of a
/// markdown image destination. This crate builds for `wasm32-unknown-unknown`
/// as well as natively, so a decoder here stays plain byte arithmetic rather
/// than reaching for a crate that may not carry the same feature set on both
/// targets. A destination that decodes to invalid UTF-8 is returned
/// unchanged: a raw, still-encoded lookup that fails is no worse than the bug
/// this is fixing, and it is never worse than a panic.
fn percent_decode_path(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// One hex nibble, or nothing if the byte is not one.
fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The same, in the shape every renderer answers in. Comrak has no failure
/// mode, so the list is always empty and every surface built on diagnostics is
/// inert for markdown.
pub fn compile(source: &str, title: &str) -> crate::diagnostic::Compiled {
    compile_with(source, title, &no_assets)
}

pub fn compile_with(source: &str, title: &str, assets: Resolve) -> crate::diagnostic::Compiled {
    crate::diagnostic::Compiled::page(render_with(source, title, assets))
}

/// The text files the host handed the module, by project path. A Quarto
/// document reads its includes and the saved results of its cells from here.
pub type Files<'a> = &'a dyn Fn(&str) -> Option<String>;

/// A Quarto source as the page the preview shows: its draft, rendered like
/// any other markdown, with what the draft had to say attached.
pub fn compile_quarto(
    source: &str,
    title: &str,
    path: &str,
    files: Files,
    assets: Resolve,
) -> crate::diagnostic::Compiled {
    let extras = crate::quarto::Extras::load(files);
    let draft = crate::quarto::draft(source, path, files, &extras, false);
    let page = render_quarto_with(&draft, title, assets);
    let mut compiled = crate::diagnostic::Compiled::page(page);
    compiled.diagnostics = draft.diagnostics;
    compiled
}

/// Compiles a source in the dialect its main file's name selects: Quarto for
/// `.qmd`, plain markdown for everything else.
pub fn compile_for(
    source: &str,
    title: &str,
    main: &str,
    files: Files,
    assets: Resolve,
) -> crate::diagnostic::Compiled {
    if crate::quarto::is_quarto(main) {
        compile_quarto(source, title, main, files, assets)
    } else {
        compile_with(source, title, assets)
    }
}

pub struct Emission {
    pub html: [usize; 2],
    pub text: String,
    pub code: bool,
    pub pos: comrak::nodes::Sourcepos,
    pub removed: Option<String>,
}

type Counter = std::rc::Rc<std::cell::Cell<usize>>;
type Observer = Option<Observation>;

pub struct Observation {
    bytes: Counter,
    positions: std::collections::HashMap<usize, comrak::nodes::Sourcepos>,
    removed: std::collections::HashMap<usize, String>,
    events: Vec<Emission>,
}

struct Counted(String, Counter);

impl Write for Counted {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.0.push_str(text);
        self.1.set(self.0.len());
        Ok(())
    }
}

pub fn observe(
    source: &str,
    title: &str,
    draft: Option<&crate::quarto::Draft>,
) -> (String, Vec<Emission>) {
    let options = with_source_positions(if draft.is_some() {
        quarto_options()
    } else {
        options()
    });
    let arena = Arena::new();
    let root = comrak::parse_document(&arena, source, &options);
    let mut removed = std::collections::HashMap::new();
    observed_tasks(root, |node, prefix| {
        removed.insert(node as *const _ as usize, prefix.to_owned());
    });
    // Hold the actual draft coordinates before the page maps them back to main.
    let positions = root
        .descendants()
        .filter(|node| matches!(node.data().value, NodeValue::Text(_) | NodeValue::Code(_)))
        .map(|node| (node as *const _ as usize, node.data().sourcepos))
        .collect();
    if let Some(draft) = draft {
        crate::quarto::source_positions(root, draft);
    }
    let mut out = Counted(String::new(), Counter::default());
    let observer = Observation {
        bytes: out.1.clone(),
        positions,
        removed,
        events: Vec::new(),
    };
    let mut events = TaskFormatter::format_document(root, &options, &mut out, Some(observer))
        .unwrap()
        .unwrap()
        .events;

    events.retain_mut(|event| {
        let [lo, hi] = event.html;
        if event.code {
            // The default formatter writes a complete code tag on entry.
            // Require its exact escaped payload anchored at the closing tag.
            let mut escaped = String::new();
            comrak::html::escape(&mut escaped, &event.text).unwrap();
            let Some(open) = out.0[lo..hi]
                .strip_suffix("</code>")
                .and_then(|s| s.strip_suffix(escaped.as_str()))
            else {
                return false;
            };
            if !open.starts_with("<code ") || !open.ends_with('>') || escaped.is_empty() {
                return false;
            }
            event.html = [lo + open.len(), hi - "</code>".len()];
        }
        true
    });
    // No asset resolver in the probe. Account for the actual Quarto table edits.
    let mut edits = Vec::new();
    let body = if draft.is_some() {
        observed_colwidths(&out.0, |start, end, new_end| {
            edits.push((start, end, new_end))
        })
    } else {
        out.0
    };
    let page = page::page(title, "", &body);
    let prefix = page
        .strip_suffix("</body>\n</html>\n")
        .unwrap()
        .strip_suffix(body.as_str())
        .unwrap()
        .len();
    events.retain_mut(|event| {
        let [lo, hi] = event.html;
        let i = edits.partition_point(|&(_, end, _)| end <= lo);
        if edits.get(i).is_some_and(|&(start, _, _)| start < hi) {
            return false;
        }
        let (_, end, new_end) = edits[..i].last().copied().unwrap_or_default();
        event.html = [lo, hi].map(|n| prefix + new_end + (n - end));
        true
    });
    (page, events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_whole_document() {
        let source =
            "# A Paper\n\nSome *emphasis*, a [link](https://example.test) and a footnote.[^1]\n\n\
                      | a | b |\n| - | - |\n| 1 | 2 |\n\n~~struck~~ and `code`\n\n[^1]: the note\n";
        let out = render(source, "A Paper");
        for wanted in [
            "<!doctype html>",
            "<title>A Paper</title>",
            "id=\"a-paper\"", // heading ids, for links into the document
            // Inline elements carry `data-sourcepos` too, so their tags are
            // matched by name only.
            "<em ",
            "emphasis</em>",
            "href=\"https://example.test\"",
            "<table",
            "<del",
            "<code",
            "footnote",
        ] {
            assert!(
                out.contains(wanted),
                "the rendered document is missing {wanted:?}"
            );
        }
        assert!(!out.contains("<script"));
    }

    #[test]
    fn plain_markdown_ignores_the_quarto_extras() {
        let source = "H~2~O, x^2^ and a note^[inline] and ~~struck~~.\n";
        let html = render_body(source);
        for absent in ["<sub>", "<sup", "footnote"] {
            assert!(!html.contains(absent), "{absent} in {html}");
        }
        assert!(html.contains("<del>struck</del>"), "{html}");
        assert!(html.contains("^[inline]"), "{html}");
    }

    #[test]
    fn quarto_options_enable_the_pandoc_extras() {
        let html = to_html(
            "H~2~O, x^2^, ~~struck~~ and a note^[inline].\n\nTerm\n: Meaning\n",
            &quarto_options(),
        );
        for wanted in [
            "H<sub>2</sub>O",
            "x<sup>2</sup>",
            "<del>struck</del>",
            "footnote-ref",
            "<dl>",
            "<dt>Term</dt>",
        ] {
            assert!(html.contains(wanted), "{wanted} missing in {html}");
        }
    }

    fn quarto_html(source: &str) -> String {
        let draft = crate::quarto::tests::compose(source).markdown;
        colwidths(&to_html(&draft, &quarto_options()))
    }

    const LONG_TABLE: &str = "| a | b |\n|---|---------|\n| 1 | this cell is long enough to push the whole row past the limit of seventy-two |\n";

    #[test]
    fn a_short_quarto_table_has_no_colgroup() {
        let html = quarto_html("| a | b |\n|---|---|\n| 1 | 2 |\n");
        assert!(
            html.contains("<table>") && !html.contains("colgroup"),
            "{html}"
        );
        assert!(!html.contains("lp-colwidths"), "{html}");
    }

    #[test]
    fn a_long_quarto_table_gets_proportional_columns() {
        let html = quarto_html(LONG_TABLE);
        assert!(
            html.contains("<table><colgroup><col style=\"width:25.00%\"><col style=\"width:75.00%\"></colgroup>"),
            "{html}"
        );
        assert!(!html.contains("lp-colwidths"), "{html}");
    }

    #[test]
    fn a_captioned_quarto_table_keeps_its_figure_and_gets_columns() {
        let html = quarto_html(&format!("{LONG_TABLE}\n: Caption {{#tbl-x}}\n"));
        let figure = html.find("<figure").expect(&html);
        let cols = html.find("<colgroup>").expect(&html);
        assert!(figure < cols && html.contains("</figure>"), "{html}");
    }

    #[test]
    fn a_marker_can_carry_table_classes() {
        assert_eq!(
            colwidths("<!-- lp-colwidths | table-striped small -->\n<table>\n<tr></tr>"),
            "<table class=\"table-striped small\">\n<tr></tr>"
        );
        assert_eq!(
            colwidths("<!-- lp-colwidths 50.00 50.00 | table-hover -->\n<table>"),
            "<table class=\"table-hover\"><colgroup><col style=\"width:50.00%\"><col style=\"width:50.00%\"></colgroup>"
        );
    }

    #[test]
    fn a_marker_without_a_table_is_dropped() {
        assert_eq!(
            colwidths("<p>x</p>\n<!-- lp-colwidths 50.00 50.00 -->\n<p>y</p>"),
            "<p>x</p>\n\n<p>y</p>"
        );
    }

    #[test]
    fn plain_markdown_tables_get_no_colgroup() {
        let html = render_body(LONG_TABLE);
        assert!(!html.contains("colgroup"), "{html}");
    }

    #[test]
    fn detects_markdown_by_extension() {
        for (name, want) in [
            ("paper.md", true),
            ("PAPER.MD", true),
            ("notes.markdown", true),
            ("paper.html", false),
            ("md", false),
            ("paper.md.html", false),
        ] {
            assert_eq!(is_markdown(name), want, "{name}");
        }
    }

    #[test]
    fn math_is_carried_as_tex_for_the_host_to_typeset() {
        let out = render_body("Let $x^*$ and $y_1^*$ be optimal, and\n\n$$\n\\begin{aligned} a &= b \\\\ c &= d \\end{aligned}\n$$\n");
        assert!(
            out.contains("<span data-math-style=\"inline\">x^*</span>"),
            "inline math was not kept as TeX: {out}"
        );
        assert!(
            out.contains("<span data-math-style=\"display\">"),
            "display math was not kept as TeX: {out}"
        );
        // What comrak would have made of the same characters without the flag.
        assert!(!out.contains("<em>"), "the stars became emphasis: {out}");
        assert!(
            !out.contains("<br"),
            "the aligned break became a line break: {out}"
        );
        assert!(
            out.contains("&amp;="),
            "the TeX inside the span is not escaped: {out}"
        );
    }

    #[test]
    fn a_dollar_amount_is_not_math() {
        let out = render_body("It costs $5 today and $10 tomorrow.\n");
        assert!(!out.contains("data-math-style"), "{out}");
        assert!(out.contains("$5 today and $10"), "{out}");
    }

    fn no_files(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn markdown_output_is_the_same_through_the_dialect_router() {
        let source = "# A Paper\n\nSome *emphasis* and a note.[^1]\n\n| a | b |\n| - | - |\n| 1 | 2 |\n\n[^1]: the note\n";
        let direct = render(source, "A Paper");
        for main in ["paper.md", "", "paper.markdown"] {
            let routed = compile_for(source, "A Paper", main, &no_files, &no_assets);
            assert!(routed.diagnostics.is_empty());
            assert_eq!(routed.into_result().unwrap(), direct, "{main}");
        }
    }

    #[test]
    fn a_qmd_compiles_its_draft_and_reports_what_it_found() {
        let source = "---\ntitle: Paper\n---\n\nSee @fig-a.\n\n```{r}\n#| label: fig-a\nplot(1)\n```\n\n```{r}\nopen\n";
        let out = compile_for(source, "Paper", "paper.qmd", &no_files, &no_assets);
        assert_eq!(out.diagnostics.len(), 1);
        assert_eq!(out.diagnostics[0].message, "quarto_cell_unfinished");
        let page = out.into_result().unwrap();
        assert!(page.contains("<h1 class=\"title\">Paper</h1>"), "{page}");
        assert!(page.contains("Figure 1"), "{page}");
    }

    #[test]
    fn raw_html_is_kept() {
        assert!(render_body("<div class=\"x\">hi</div>\n").contains("<div class=\"x\">"));
    }

    #[test]
    fn each_task_state_has_its_class_and_checkbox() {
        let html = render_body(
            "- [ ] todo\n- [/] doing\n- [x] done\n- [X] also done\n- [-] cancelled\n- [?] other\n",
        );
        for wanted in [
            "<li class=\"task task-todo\"><input type=\"checkbox\" disabled=\"\" /> todo</li>",
            "<li class=\"task task-doing\"><input type=\"checkbox\" disabled=\"\" /> doing</li>",
            "<li class=\"task task-done\"><input type=\"checkbox\" checked=\"\" disabled=\"\" /> done</li>",
            "<li class=\"task task-done\"><input type=\"checkbox\" checked=\"\" disabled=\"\" /> also done</li>",
            "<li class=\"task task-cancelled\"><input type=\"checkbox\" disabled=\"\" /> cancelled</li>",
            "<li>[?] other</li>",
        ] {
            assert!(html.contains(wanted), "{wanted} missing in {html}");
        }
    }

    #[test]
    fn an_unknown_box_stays_a_plain_item() {
        let html = render_body("- [?] not a box\n");
        assert!(html.contains("<li>[?] not a box</li>"), "{html}");
        assert!(!html.contains("task"), "{html}");
    }

    #[test]
    fn a_link_after_a_box_lookalike_is_still_a_link() {
        let html = render_body("- [a](http://x.y) link\n");
        assert!(html.contains("<a href=\"http://x.y\">a</a> link"), "{html}");
        assert!(!html.contains("task"), "{html}");
    }

    #[test]
    fn nested_task_items_keep_their_states() {
        let html = render_body("- [/] parent\n  - [-] child\n");
        assert!(html.contains("task-doing"), "{html}");
        assert!(html.contains("task-cancelled"), "{html}");
    }

    #[test]
    fn an_ordered_list_takes_task_items_too() {
        let html = render_body("1. [/] one\n");
        assert!(html.contains("<li class=\"task task-doing\">"), "{html}");
    }

    #[test]
    fn a_loose_task_list_keeps_its_paragraphs() {
        let html = render_body("- [/] one\n\n- [-] two\n");
        assert!(
            html.contains(
                "<li class=\"task task-doing\"><input type=\"checkbox\" disabled=\"\" /> "
            ),
            "{html}"
        );
        assert!(html.contains("<p>one</p>"), "{html}");
    }

    #[test]
    fn a_box_alone_on_its_line_is_a_task() {
        let html = render_body("- [/]\n");
        assert!(html.contains("task-doing"), "{html}");
    }

    #[test]
    fn a_box_without_a_space_after_it_is_literal_text() {
        let html = render_body("- [/]no space\n");
        assert!(html.contains("[/]no space"), "{html}");
        assert!(!html.contains("task-doing"), "{html}");
    }

    #[test]
    fn a_page_carries_the_source_lines_of_its_blocks() {
        let html = render("# Title\n\nPara one.\n\n- item\n", "Title");
        assert!(html.contains("data-sourcepos=\"1:1-1:7\""), "{html}");
        assert!(html.contains("<p data-sourcepos=\"3:1-3:9\">"), "{html}");
    }

    #[test]
    fn a_page_after_front_matter_counts_the_front_matter_lines() {
        // Comrak numbers the whole file, so the paragraph is on line 5.
        let html = render("---\ntitle: Paper\n---\n\nPara.\n", "Paper");
        assert!(
            html.contains("<p data-sourcepos=\"5:1-5:5\">Para.</p>"),
            "{html}"
        );
    }

    #[test]
    fn a_quarto_page_names_the_lines_of_the_qmd_not_of_its_draft() {
        // The title block takes the place of the front matter, and the cell
        // is shown as a block of its own, so the draft is not the file.
        let source = "---\ntitle: Paper\n---\n\nIntro.\n\n```{r}\n#| label: fig-a\nplot(1)\n```\n\nAfter the cell.\n";
        let page = compile_for(source, "Paper", "paper.qmd", &no_files, &no_assets)
            .into_result()
            .unwrap();
        assert!(
            page.contains("<p data-sourcepos=\"5:1-5:6\">Intro.</p>"),
            "{page}"
        );
        assert!(
            page.contains("<p data-sourcepos=\"12:1-12:15\">After the cell.</p>"),
            "{page}"
        );
    }

    #[test]
    fn a_page_task_item_carries_its_source_line() {
        let html = render("- [x] done\n", "T");
        assert!(
            html.contains("<li class=\"task task-done\" data-sourcepos=\"1:1-1:10\">"),
            "{html}"
        );
    }
}
