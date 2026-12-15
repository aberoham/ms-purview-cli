//! `purview kql`: the guard's verdict on a query, computed locally with no
//! sign-in (`docs/SPEC.md` section 3.5). It takes no override: it reports
//! what the guard would decide.

use std::io::Write;

use serde_json::Value;

use super::Produced;
use crate::env::Env;
use crate::error::Result;
use crate::kql::guard::{generic_query, LeafReport};
use crate::kql::{analyse, GuardConfig};
use crate::output::{
    error_value, sanitize, selected_indices, write_rows, OutputFormat, OutputOptions,
};

/// The table columns, which `--select` may name.
pub const COLUMNS: &[&str] = &["COLUMN", "FIELD", "VALUE", "NEGATED", "CLASS", "RULE"];

/// Checks `kql` and prints the report. A query outside the grammar is the
/// error `KqlNotUnderstood`. A query that is not narrowed exits 1 with
/// `GenericQuery` after the report: in a table, the report goes to stdout
/// and the error to stderr; under `--json` one document holds both, as
/// `{"analysis": …, "error": …}`, whatever `--results-only` says.
pub fn run(
    env: &mut Env,
    output: &OutputOptions,
    kql: &str,
    config: &GuardConfig,
) -> Result<Produced> {
    selected_indices(&output.select, COLUMNS)?;
    let analysis = analyse(kql, config)?;
    if output.format == OutputFormat::Json {
        // The parser refuses a URL, so the query and its values are
        // printed as given; registered secrets are still redacted when the
        // document is printed.
        let report = serde_json::to_value(&analysis)?;
        if analysis.narrowed {
            return Ok(Produced::success(Some(output.json_value(&report, 1)?)));
        }
        let mut document = error_value(&generic_query(&analysis));
        if let Value::Object(object) = &mut document {
            object.insert("analysis".to_owned(), report);
        }
        return Ok(Produced {
            exit_code: 1,
            document: Some(document),
        });
    }
    let rows: Vec<Vec<String>> = analysis
        .leaves
        .iter()
        .map(|leaf| row(leaf, &env.redactor))
        .collect();
    if output.format == OutputFormat::Table {
        writeln!(
            env.stdout,
            "kql: {}",
            // The table removes a carriage return, which separates
            // tokens, so it is shown as a space, as tabs and line feeds are.
            sanitize(&crate::redact::shown(kql, &env.redactor).replace('\r', " "))
        )?;
    }
    write_rows(&mut env.stdout, output, COLUMNS, &rows)?;
    if output.format == OutputFormat::Table {
        writeln!(
            env.stdout,
            "verdict: {}",
            if analysis.narrowed {
                "narrowed"
            } else {
                "not narrowed"
            }
        )?;
        // Every word that narrows only by rule 7, even inside a phrase
        // another rule decided, as the write plans name them.
        if let Some(warning) = crate::kql::guard::uncommon_warning(&analysis.uncommon_words()) {
            writeln!(
                env.stdout,
                "warning: {}",
                sanitize(&crate::redact::shown(&warning, &env.redactor))
            )?;
        }
        if let Some(warning) = crate::kql::guard::participants_warning(kql, config) {
            writeln!(env.stdout, "warning: {warning}")?;
        }
        // Fixed text and columns only: no word of the query.
        for line in crate::kql::guard::near_lines(&analysis.near) {
            writeln!(env.stdout, "note: {line}")?;
        }
        if !analysis.near.is_empty() {
            writeln!(env.stdout, "note: {}", crate::kql::guard::NEAR_SCOPE)?;
        }
    }
    if analysis.narrowed {
        Ok(Produced::success(None))
    } else {
        Err(generic_query(&analysis))
    }
}

/// A leaf as a table row. The value goes through `redact::shown`, as
/// tenant text does in every human view: a saved search's query is
/// tenant text.
fn row(leaf: &LeafReport, redactor: &crate::redact::Redactor) -> Vec<String> {
    let shown = crate::redact::shown(&leaf.value, redactor);
    let value = if leaf.quoted {
        format!("\"{shown}\"")
    } else {
        shown
    };
    let rule = match (leaf.rule, leaf.tokens.len()) {
        (Some(number), _) => format!("{number}: {}", leaf.reason),
        (None, 0) => leaf.reason.clone(),
        (None, _) => {
            let tokens: Vec<String> = leaf
                .tokens
                .iter()
                .map(|token| {
                    format!(
                        "{} {}",
                        crate::redact::shown(&token.token, redactor),
                        token.rule
                    )
                })
                .collect();
            format!("{} ({})", leaf.reason, tokens.join(", "))
        }
    };
    vec![
        leaf.column.to_string(),
        leaf.field.to_owned(),
        value,
        if leaf.negated { "yes" } else { "" }.to_owned(),
        leaf.class.to_owned(),
        rule,
    ]
}
