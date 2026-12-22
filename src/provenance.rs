//! A page and the source range each piece of its text came from, for a host
//! that edits the source through the page. All offsets are UTF-8 bytes.

use crate::{markdown, quarto};
use serde_json::{json, Value};
use std::collections::HashMap;
use wasm_helpers::provenance::align_punctuation;

#[derive(Clone, Copy)]
struct Line<'a> {
    file: &'a str,
    start: usize,
    body: &'a str,
}

fn lines<'a>(file: &'a str, source: &'a str) -> Vec<Line<'a>> {
    let mut offset = 0;
    source
        .split('\n')
        .map(|s| {
            let start = offset;
            offset += s.len() + 1;
            Line {
                file,
                start,
                body: s.strip_suffix('\r').unwrap_or(s),
            }
        })
        .collect()
}

fn emission(event: markdown::Emission, map: &[Option<Line<'_>>], page: &str, out: &mut Vec<Value>) {
    let pos = event.pos;
    let text = event.text.as_str();
    let unplaced = |origin: &str| json!({"html":event.html,"text":text,"origin":origin});
    if pos.start.line == 0 || pos.start.line != pos.end.line || pos.start.column == 0 {
        return out.push(unplaced("unknown"));
    }
    let Some(line) = map.get(pos.start.line - 1) else {
        return out.push(unplaced("unknown"));
    };
    let Some(line) = line else {
        return out.push(unplaced("generated"));
    };
    // Comrak reports one-based byte columns with an inclusive end. Custom
    // task promotion removes a prefix without updating the AST coordinates.
    let (lo, hi) = (pos.start.column - 1, pos.end.column);
    let removed = event.removed.as_deref().unwrap_or("");
    let Some(raw) = line.body.get(lo..hi).and_then(|s| s.strip_prefix(removed)) else {
        return out.push(unplaced("unknown"));
    };
    let from = line.start + lo + removed.len();
    let to = line.start + hi;
    let mut emit = |html: [usize; 2], range: [usize; 2], value: &str, origin: &str| {
        out.push(json!({"html":html,"text":value,"origin":origin,"file":line.file,"range":range}));
    };
    if event.code {
        // The parser includes the delimiters in the position. Keep padded
        // or newline-normalized spans locked even when their contents recur.
        let inner = raw.strip_prefix('`').and_then(|s| s.strip_suffix('`'));
        return if inner == Some(text) {
            emit(event.html, [from + 1, to - 1], text, "inline-code")
        } else {
            emit(event.html, [from, to], text, "transformed")
        };
    }
    if raw == text {
        return emit(event.html, [from, to], text, "literal");
    }
    // Split only when escaping reconstructs the exact HTML byte range.
    let Some(pieces) = align_punctuation(raw, text) else {
        return emit(event.html, [from, to], text, "transformed");
    };
    let rendered = page.get(event.html[0]..event.html[1]);
    let mut escaped = String::new();
    comrak::html::escape(&mut escaped, text).ok();
    if rendered == Some(escaped.as_str()) {
        let mut html_at = event.html[0];
        for piece in pieces {
            let value = &text[piece.text];
            let mut html_piece = String::new();
            comrak::html::escape(&mut html_piece, value).ok();
            let html_end = html_at + html_piece.len();
            emit(
                [html_at, html_end],
                [from + piece.raw.start, from + piece.raw.end],
                value,
                if piece.transformed {
                    "transformed"
                } else {
                    "literal"
                },
            );
            html_at = html_end;
        }
    } else {
        emit(event.html, [from, to], text, "transformed");
    }
}

fn run(request: &Value) -> Result<Value, &'static str> {
    let main = request["main"].as_str().ok_or("missing main")?;
    let texts = request["texts"].as_object().ok_or("missing texts")?;
    let get = |path: &str| texts.get(path)?.as_str();
    let files = |path: &str| get(path).map(str::to_owned);
    let source = get(main).ok_or("missing main source")?;
    let title = request["title"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| markdown::title_of(source));
    let mut origins = HashMap::new();
    let draft = quarto::is_quarto(main).then(|| {
        quarto::observed_draft(
            source,
            main,
            &files,
            &quarto::Extras::load(&files),
            false,
            |i, file, line| {
                origins.insert(i, (file.to_owned(), line));
            },
        )
    });
    let input = draft.as_ref().map_or(source, |d| d.markdown.as_str());
    let map: Vec<_> = if draft.is_some() {
        // Validate each whole line once, including lines from block includes.
        let mut index = HashMap::new();
        input
            .split('\n')
            .enumerate()
            .map(|(i, body)| {
                let (file, line) = origins.get(&i)?;
                let source = get(file)?;
                let original = index
                    .entry(file)
                    .or_insert_with(|| lines(file, source))
                    .get(*line)?;
                (original.body == body).then_some(*original)
            })
            .collect()
    } else {
        lines(main, source).into_iter().map(Some).collect()
    };
    let (page, events) = markdown::observe(input, &title, draft.as_ref());
    let mut rows = Vec::with_capacity(events.len());
    for event in events {
        emission(event, &map, &page, &mut rows);
    }
    Ok(json!({ "html": page, "emissions": rows }))
}

/// Answers one request as JSON. A request it cannot serve is an `error`.
pub fn answer(request: &str) -> String {
    serde_json::from_str(request)
        .map_err(|_| "invalid JSON".to_owned())
        .and_then(|request| run(&request).map_err(|error| error.to_string()))
        .unwrap_or_else(|error| json!({ "error": error }))
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every literal piece names source bytes equal to its text, at the place in
    /// the page where that text stands, and the page is the ordinary one.
    fn literals(main: &str, texts: Value, ordinary: &str) -> Vec<String> {
        let request = json!({ "main": main, "texts": texts, "capture": true });
        let reply: Value = serde_json::from_str(&answer(&request.to_string())).unwrap();
        let html = reply["html"].as_str().unwrap();
        assert_eq!(html, ordinary);
        let at = |value: &Value, i: usize| value[i].as_u64().unwrap() as usize;
        let mut found = Vec::new();
        for piece in reply["emissions"].as_array().unwrap() {
            if piece["origin"] != "literal" {
                continue;
            }
            let (text, range) = (piece["text"].as_str().unwrap(), &piece["range"]);
            let source = texts[piece["file"].as_str().unwrap()].as_str().unwrap();
            assert_eq!(&source[at(range, 0)..at(range, 1)], text);
            let shown = &html[at(&piece["html"], 0)..at(&piece["html"], 1)];
            assert_eq!(shown, crate::page::escape(text));
            found.push(text.to_owned());
        }
        found
    }

    fn ordinary(main: &str, texts: &Value) -> String {
        let files = |path: &str| texts.get(path)?.as_str().map(str::to_owned);
        let source = texts[main].as_str().unwrap();
        let title = markdown::title_of(source);
        match markdown::compile_for(source, &title, main, &files, &markdown::no_assets).output {
            Some(crate::diagnostic::RenderedDocument::Html(page)) => page,
            _ => panic!("no page"),
        }
    }

    #[test]
    fn prose_names_its_bytes() {
        let texts = json!({ "a.md": "# Café\n\nIt's *very* fine & done.\n\n- [x] a task\n" });
        let page = ordinary("a.md", &texts);
        let found = literals("a.md", texts, &page);
        for text in ["Café", "very", "a task"] {
            assert!(found.iter().any(|piece| piece == text), "{text}: {found:?}");
        }
    }

    #[test]
    fn a_quarto_include_names_the_included_file() {
        let texts = json!({
            "a.qmd": "Before.\n\n{{< include b.qmd >}}\n\nAfter.\n", "b.qmd": "Inside the other file.\n"
        });
        let page = ordinary("a.qmd", &texts);
        let found = literals("a.qmd", texts, &page);
        assert!(found.iter().any(|piece| piece == "Before."), "{found:?}");
        assert!(
            found.iter().any(|piece| piece == "Inside the other file."),
            "{found:?}"
        );
    }

    #[test]
    fn a_request_it_cannot_read_is_an_error() {
        assert!(answer("{").contains("error"));
        assert!(answer("{\"main\": \"a\", \"texts\": {}}").contains("error"));
    }
}
