//! The Clap command tree, dispatch, and the top-level printer that turns a
//! command's `Outcome` or error into output and an exit code.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{error::ErrorKind, Args, CommandFactory, Parser, Subcommand};
use serde_json::{json, Value};

use crate::auth::{self, IdentityClient};
use crate::commands::{self, Session};
use crate::config::{self, AccountRecord, ClientConfig, Config};
use crate::env::{Env, LoginWrite};
use crate::error::{PurviewError, Result};
use crate::graph::{GraphClient, GraphSettings, DEFAULT_TIMEOUT, MAX_TIMEOUT_SECONDS};
use crate::model::valid::{self, CaseKey, HoldKey, ReviewSetKey, SearchKey};
use crate::output::{
    error_value, sanitize, sanitize_multiline, write_rows, OutputFormat, OutputOptions,
};
use crate::poll;
use crate::routes::OperationId;
use crate::routes::{Query, ReadRoute};
use crate::safety::{
    self, ApprovalSettings, Decision, NotApplied, Planned, Preflight, WriteCommand,
};
use crate::secrets::{delete_value, entry_exists, token_key, CredentialLock};
use crate::token::{Access, Credential, IdentityEndpoint, StoredPrincipal, StoredTokenProvider};
use crate::trace::TraceSink;

/// The commands that wait by default and take `--no-wait`, as Clap's
/// usage names them.
const WAITS_BY_DEFAULT: &[&str] = &["estimate", "report", "export create"];

/// The command line. Clap never reads the process environment here: flag
/// defaults come from `Env::vars` (see `FlagDefaults`).
#[derive(Debug, Clone, Parser)]
#[command(
    name = "purview",
    // Fixed, so usage reads `purview` and not `purview.exe` on Windows.
    bin_name = "purview",
    about = "Microsoft Purview eDiscovery (Premium) from the terminal, through Microsoft Graph",
    // `--version` and `-V` print what `purview version` prints (version_line).
    version = VERSION,
    propagate_version = true,
    after_help = "\
Examples:
  purview auth login --client-id <application-client-id> --tenant-id <tenant-id>
  purview auth status
  purview case list --status active
  purview search list <case>
  purview operation get <case> <op> --wait
  purview kql --term orders-api --participant alex@contoso.example
  purview version --json",
    next_help_heading = "Global Options"
)]
struct Cli {
    #[command(flatten)]
    globals: GlobalArgs,
    #[command(subcommand)]
    command: Command,
}

/// The options every command takes. Kept apart from `Cli` so that the
/// write runner's test entry, `execute_write_with`, parses the same ones.
#[derive(Debug, Clone, Args)]
#[command(next_help_heading = "Global Options")]
struct GlobalArgs {
    #[arg(
        long,
        global = true,
        help = "Print JSON, as {\"results\": ..., \"count\": ...} [env: PURVIEW_JSON=true]"
    )]
    json: bool,
    #[arg(
        long,
        global = true,
        help = "With --json, print the results without the {results, count} envelope \
[env: PURVIEW_RESULTS_ONLY=true]"
    )]
    results_only: bool,
    #[arg(
        long,
        global = true,
        help = "Print lists as tab-separated values with no header row [env: PURVIEW_PLAIN=true]"
    )]
    plain: bool,
    #[arg(
        long,
        global = true,
        value_name = "COLS",
        help = "Table or --plain columns to print, by header name, comma-separated \
[env: PURVIEW_SELECT]"
    )]
    select: Option<String>,
    #[arg(
        long,
        global = true,
        value_name = "EMAIL",
        help = "Stored account to use, by its address or the upn recorded at sign-in, ignoring \
case (default: the default account) [env: PURVIEW_ACCOUNT]"
    )]
    account: Option<String>,
    #[arg(
        long,
        global = true,
        help = "Never prompt; a command that needs input fails instead [env: PURVIEW_NO_INPUT=true]"
    )]
    no_input: bool,
    #[arg(
        short,
        long,
        global = true,
        help = "Log each Microsoft Graph request, and each token refresh made for it or by 'auth \
refresh', on stderr through the redactor [env: PURVIEW_VERBOSE=true]"
    )]
    verbose: bool,
    #[arg(
        long,
        global = true,
        value_name = "SECS",
        help = "Timeout for each Microsoft Graph request; 0 means 60, at most 600 \
[env: PURVIEW_TIMEOUT]"
    )]
    timeout: Option<String>,
    #[arg(
        long,
        global = true,
        value_name = "DIR",
        help = "Record each Microsoft Graph exchange as a JSON file in DIR, without tokens or \
request headers; the files hold tenant data [env: PURVIEW_TRACE_DIR]"
    )]
    trace: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "In JSON, wrap text that tenant users wrote (names, descriptions, queries, file \
names, addresses, identities) in [UNTRUSTED:<id>] markers [env: PURVIEW_WRAP_UNTRUSTED=true]"
    )]
    wrap_untrusted: bool,
    #[arg(
        long,
        global = true,
        help = "Approve a write without being asked [env: PURVIEW_YES=true]"
    )]
    yes: bool,
    #[arg(
        long,
        global = true,
        help = "For a write: run the read-only checks, print the plan and send nothing; wins \
over --yes"
    )]
    dry_run: bool,
    #[arg(
        long,
        global = true,
        help = "Refuse every command that would change Purview, before sign-in \
[env: PURVIEW_NO_WRITE=true]"
    )]
    no_write: bool,
}

#[derive(Debug, Clone, Subcommand)]
enum Command {
    #[command(
        about = "Sign in, refresh, check, list and sign out accounts",
        long_about = "\
Sign in, refresh, check, list and sign out accounts. Tokens are kept only in \
the operating system's credential store.",
        after_help = "\
Examples:
  purview auth login --client-id <application-client-id> --tenant-id <tenant-id>
  purview auth refresh
  purview auth status
  purview auth list
  purview auth logout --account alex@contoso.example"
    )]
    Auth(AuthArgs),
    #[command(
        about = "List, show, create and close eDiscovery cases",
        after_help = "\
Examples:
  purview case list
  purview case list --status active --mine
  purview case list --name orders --created-after 2026-01-01
  purview case get <case>
  purview case create --topic \"Orders review\" --dry-run"
    )]
    Case(CaseArgs),
    #[command(
        about = "List, show and create the searches in a case",
        after_help = "\
Examples:
  purview search list <case>
  purview search get <case> <search> --json
  purview search create <case> --name orders-api-mail --term orders-api \\
    --participant alex@contoso.example --dry-run"
    )]
    Search(SearchArgs),
    #[command(
        about = "List and show the hold policies in a case, place a hold on mailboxes, or release one",
        long_about = "\
List and show the hold policies in a case, place a preservation hold on \
named people's mailboxes, or release one hold policy. hold list and hold get \
only read. hold create, hold source add and hold release change Purview: each \
shows a plan and sends it only when approved. No command here changes a \
hold's query or removes a single source.",
        after_help = "\
Examples:
  purview hold list <case>
  purview hold get <case> --hold-id <id>
  purview hold get <case> <hold> --json
  purview hold create <case> --person alex@contoso.example --dry-run
  purview hold source add <case> --hold-id <id> --person alex@contoso.example --dry-run"
    )]
    Hold(HoldArgs),
    #[command(
        name = "review-set",
        about = "List, show, create, add to and export the review sets in a case",
        long_about = "\
List and show the review sets in a case and their saved queries, create an \
empty review set, copy a search's results into one, and export one. 'list' \
and 'get' only read; 'create', 'add' and 'export' change Purview after an \
approved plan. Nothing here removes items from a review set or deletes one.",
        after_help = "\
Examples:
  purview review-set list <case>
  purview review-set get <case> --review-set-id <id>
  purview review-set get <case> <review-set> --json"
    )]
    ReviewSet(ReviewSetArgs),
    #[command(
        about = "List and show a case's operations: estimates, item reports and exports",
        after_help = "\
Examples:
  purview operation list <case>
  purview operation list <case> --resolve --action report
  purview operation get <case> <op>
  purview operation get <case> <op> --wait --wait-timeout 30m"
    )]
    Operation(OperationArgs),
    #[command(
        about = "Download an operation's files: estimate and item reports, export parts",
        long_about = "\
Download an operation's files. The operation is read again for current \
download addresses, and each file is streamed to a temporary file, checked \
(its size, and that it is a zip), then published under a name made safe for \
the file system. manifest.json in the directory records each file's size \
and SHA-256; a file already recorded and unchanged is not fetched again. \
An add to a review set's file is checked against Content-Length, not the \
size Graph gives, which is not its length; JSON gives that size as \
declaredSize.

Files go to cases/<case-id>/<operation-id>/ under the user data directory \
(config.json defaults.data_dir changes it), or to --out. An existing file \
that is not a recorded download is never replaced without --overwrite. A \
file that cannot be downloaded, or an operation that finished without \
succeeding, exits 4 after the other files are written.",
        after_help = "\
Examples:
  purview download <case> <op>
  purview download <case> <op> --out ./evidence --json
  purview download <case> <op> --file <name> --overwrite"
    )]
    Download(DownloadArgs),
    #[command(
        about = "Run a search's estimate: hit counts per location, without collecting items",
        long_about = "\
Run an estimate of a search: the counts of items and locations with hits, \
without collecting any item. Before anything is sent, the search must cover \
all tenant mailboxes with no custodian, non-custodial or additional sources, \
or be a search over named sources whose additional sources equal the intended \
list in its description ('search create' with --person or --team); and its query must pass \
the guard against generic tenant-wide searches (--allow-generic with --reason \
overrides a query that is not narrowed; on a named search the generic-term \
rule does not apply). An estimate of the case not yet \
finished may be a duplicate, and needs --allow-concurrent, or --after-running \
to wait for it.

After approval, the estimate is polled to its end, then its report zip is \
downloaded and read: collection is complete when every location was \
searched, incomplete when one failed, and unchecked when the zip was not \
read. An estimate can succeed while locations failed; --strict makes that \
exit 4. The command waits by default, so it takes no --wait; --no-wait \
submits and stops.

In a script, an exit 4 under --strict is not always a failure. Pass --json \
and read the document: when results.result.operationStatus is succeeded and \
every code in outcome.reasons is FailedLocations or EvidenceMissing, the \
estimate exists and a report or export may go on, with the caveat that a \
location was not searched in full or that the collection could not be \
checked. Treat any other exit 4 as a failure. The report or export still \
checks the size and age of the search's latest estimate itself. The order is: estimate, check collection, then report or \
export. After the search changes, run estimate again first, because a \
report or export refuses, unless --allow-large with --reason, an estimate \
older than the search's last change.

This command changes Purview: it shows a plan and sends it only \
when approved, by --yes or by answering y at a terminal.",
        after_help = "\
Examples:
  purview estimate <case> <search> --dry-run
  purview estimate <case> <search> --yes --strict
  purview estimate <case> <search> --yes --no-wait --json"
    )]
    Estimate(EstimateArgs),
    #[command(
        about = "Run a search's item report: one row of metadata per item copy, no content",
        long_about = "\
Run an item report of a search: a zip with one row of metadata (sender, \
recipients, subject, dates, location) per copy of each item found, and no \
message bodies or attachments. The search gets the same checks as for \
estimate: every tenant mailbox with no sources, or named sources equal to \
its intended list, and a query that passes the guard (--allow-generic with \
--reason overrides a query that is not narrowed).

The size of the search's latest estimate, times \
volume.size_factor_teams_context (default 4) when Teams context is on and \
the query can match Teams items, must \
be within volume.max_export_size in config.json (default 10GiB). A larger estimate, \
no estimate, a failed one or one older than the search's last change is \
refused: run estimate first, narrow the query, or pass --allow-large with \
--reason. In a script the order is: estimate, check its collection, then \
report; an estimate that exits 4 under --strict but finished as succeeded \
still counts as the search's estimate (see 'estimate --help'). A report can hold more rows than the estimate counts items, \
many per estimated item with Teams context on. Teams context is the \
messages around each Teams hit; choose it for each run with exactly one of \
--teams-context and --no-teams-context, which is checked before sign-in. \
defaults.teams_context in config.json no longer decides. An item report or \
export of the case not yet finished may be a duplicate, and needs --allow-concurrent, \
or --after-running to wait for it. The reasons of the overrides \
go into the operation's description.

After approval, the report is polled to its end, then its zip is \
downloaded and its Locations file read: collection is complete when every \
location was searched, incomplete when one failed, and unchecked when the \
zip was not read. --strict makes incomplete or unchecked exit 4. The \
command waits by default, so it takes no --wait; --no-wait submits and \
stops. This command changes Purview: it shows a plan and sends it only when approved, \
by --yes or by answering y at a terminal.",
        after_help = "\
Examples:
  purview report <case> <search> --no-teams-context --dry-run
  purview report <case> <search> --no-teams-context --yes --strict
  purview report <case> <search> --teams-context --yes --allow-large --reason \"approved by the requester\""
    )]
    Report(ReportArgs),
    #[command(
        about = "Export a search's items as .msg files, and read the exported items",
        after_help = "\
Examples:
  purview export create <case> <search> --teams-context --dry-run
  purview export create <case> <search> --teams-context --yes --strict
  purview export index <items.zip> --report <Reports-…zip> > index.jsonl
  purview export read Items.1.001.export.zip > items.jsonl"
    )]
    Export(ExportArgs),
    #[command(
        about = "Check a query against the guard against generic tenant-wide searches",
        long_about = "\
Build a Keyword Query Language (KQL) query from the query flags, or take one \
with --kql, and check it as the guard of the search commands does. Every \
branch of the query that can match a message must be narrowed, by a \
specific term or by participants: on a full address. Prints the query, each \
term and restriction with its class and the rule that decided it, and the \
verdict. Exits 0 if the query is narrowed and 1 otherwise. Runs locally, \
with no sign-in; --agreed-term, and guard.specific_terms and \
guard.generic_terms in config.json, change how terms are classified. A \
single word that is not a common English word counts as a name, so check \
words in other languages. docs/safety.md has the rules.",
        after_help = "\
Examples:
  purview kql --term orders-api --participant alex@contoso.example
  purview kql --term retention --participant alex@contoso.example --since 2025-01-01
  purview kql --kql '\"orders-api\" AND NOT from:noreply@notify.example' --json"
    )]
    Kql(QueryArgs),
    #[command(
        about = "Read an estimate or report zip on this computer",
        long_about = "\
Read an estimate or item report zip that 'purview download' wrote, with no \
sign-in: the locations searched with their hits, the locations that failed, \
the summary and settings, or an item report's unique items. The zip is read in memory through limits on \
its entries and sizes (config.json limits), and nothing is extracted. <ZIP> may \
also be a folder holding the files of an unzipped report: its own regular \
files are read under the same limits on their number and sizes, no subfolder \
is read and no link is followed, the path given included. In place of <ZIP>, \
a case id and an operation id read that operation's downloaded report from \
the data directory, found through its manifest.json; nothing is looked up on \
the network, so a case name cannot be used, and a report that is not \
downloaded is an error that names 'purview operation get <case> <op> --check'.",
        after_help = "\
Examples:
  purview parse locations <zip> --top 10 --with-hits
  purview parse locations <case-id> <op-id> --top 10
  purview parse failures <zip> --json
  purview parse summary <zip>
  purview parse items <zip> > items.jsonl
  purview parse profile <zip> --top 10"
    )]
    Parse(ParseArgs),
    #[command(
        about = "Show the version, commit and build target",
        after_help = "\
Examples:
  purview version
  purview version --json"
    )]
    Version,
}

#[derive(Debug, Clone, Args)]
struct ParseArgs {
    #[command(subcommand)]
    command: ParseCommand,
}

#[derive(Debug, Clone, Subcommand)]
enum ParseCommand {
    #[command(
        about = "List the locations searched, most hits first",
        long_about = "\
List the rows of the zip's Locations-*.csv, sorted by Count, most first, \
then by location and subtype.",
        after_help = "\
Examples:
  purview parse locations <zip> --top 10
  purview parse locations <zip> --with-hits --subtype archive --json"
    )]
    Locations {
        #[arg(
            value_name = "ZIP",
            help = "An estimate or report zip, or a folder of its files"
        )]
        zip: PathBuf,
        #[arg(
            value_name = "OP",
            help = "With a case id in place of ZIP: the operation whose downloaded report to read"
        )]
        op: Option<String>,
        #[arg(long, value_name = "N", help = "Only the first N locations")]
        top: Option<usize>,
        #[arg(long, help = "Only locations with at least one hit")]
        with_hits: bool,
        #[arg(long, value_enum, help = "Only primary, archive or system mailboxes")]
        subtype: Option<SubTypeArg>,
    },
    #[command(
        about = "List the locations that were not searched in full",
        long_about = "\
List the failed locations: the Locations-*.csv rows with Status Failed and \
the Statistics-*.csv rows with StatType Error, joined by location and \
subtype. An operation can succeed while locations failed.",
        after_help = "\
Examples:
  purview parse failures <zip>"
    )]
    Failures {
        #[arg(
            value_name = "ZIP",
            help = "An estimate or report zip, or a folder of its files"
        )]
        zip: PathBuf,
        #[arg(
            value_name = "OP",
            help = "With a case id in place of ZIP: the operation whose downloaded report to read"
        )]
        op: Option<String>,
    },
    #[command(
        about = "Compare the failed locations of several estimates of one query",
        long_about = "\
Read several estimates of one query and list each location that failed in at \
least one of them, with whether another run searched it in full. A location \
is searched in full only where a run has a row for it with the status \
Succeeded and no Statistics error; being absent from a run's failures shows \
nothing. A failure that names no subtype has an entry of its own, which a run \
whose files could be checked shows searched in full when it records no failure \
for the location and has every row that any run lists for it and a row of every \
subtype a failure names, each Succeeded, provided a run that records the failure \
lists the location by subtype. COVERAGE is searchedInFull, failed (a run records a failure and none \
shows it searched in full), or notEstablished. The zips must be estimates whose Locations files repeat the \
same query (a run that gives none is read with a warning) and whose Summary files, where they give \
a search name or a case name, give the same one unless --allow-renamed is given (of several runs, one that gives no search name is read \
with a warning). Under --json, allSearchedInFull is true when at least one location is listed and every location \
listed, and every --mailbox, has a run that shows it searched in full; without --json the last line on standard error says so.",
        after_help = "\
Examples:
  purview parse coverage <zip> --also <zip-of-the-rerun>
  purview parse coverage <zip> --also <zip> --mailbox alex@contoso.example --json"
    )]
    Coverage {
        #[arg(value_name = "ZIP", help = "An estimate zip, or a folder of its files")]
        zip: PathBuf,
        #[arg(
            value_name = "OP",
            help = "With a case id in place of ZIP: the operation whose downloaded report to read"
        )]
        op: Option<String>,
        #[arg(
            long,
            value_name = "ZIP",
            help = "Another estimate of the same query, as a zip or a folder of its files; repeatable"
        )]
        also: Vec<PathBuf>,
        #[arg(
            long,
            value_name = "ADDRESS",
            help = "Show this mailbox whatever the runs found, as notEstablished when none lists it; repeatable"
        )]
        mailbox: Vec<String>,
        #[arg(
            long,
            help = "List every location, not only those that failed in a run"
        )]
        all: bool,
        #[arg(
            long,
            help = "Read runs whose search or case names differ as estimates of one search that was renamed; sameSearchVerified is then false"
        )]
        allow_renamed: bool,
    },
    #[command(
        about = "Show the summary and settings",
        after_help = "\
Examples:
  purview parse summary <zip> --json"
    )]
    Summary {
        #[arg(
            value_name = "ZIP",
            help = "An estimate or report zip, or a folder of its files"
        )]
        zip: PathBuf,
        #[arg(
            value_name = "OP",
            help = "With a case id in place of ZIP: the operation whose downloaded report to read"
        )]
        op: Option<String>,
    },
    #[command(
        about = "List the unique items of an item report",
        long_about = "\
Read the Items_N_*.csv files of an item report zip, or the Items_N-*.csv \
files of an add to a review set's report, and write one JSON Lines record per \
unique item, after the whole report is read. An item report has \
one row per copy of an item in each mailbox; rows are counted as copies of \
one item by Internet message ID, else Immutable ID, else a SHA-256 of Item \
class, Date, Sender, Subject/Title and Conversation name (keyKind hash). \
Each record has key, keyKind, class, date, sender, senderDomain, \
recipientCount, title, conversationType, workload, copies, locations (the \
number of distinct mailboxes), hasAttachment, immutableId and \
internetMessageId. --all-rows writes one record per row instead, as it is \
read, with locationId in place of copies and locations. The filters apply to \
rows before they are counted. A summary goes to standard error.",
        after_help = "\
Examples:
  purview parse items <zip> > items.jsonl
  purview parse items <zip> --since 2026-07-01 --until 2026-07-31 --class IPM.Note
  purview parse items <zip> --all-rows --sender alex@contoso.example > rows.jsonl
  purview --json parse items <zip> --subject-regex '(?i)invoice'"
    )]
    Items(ParseItemsArgs),
    #[command(
        about = "Count an item report's unique items by class, sender, conversation and date",
        long_about = "\
Read the Items_N_*.csv (or Items_N-*.csv) files of an item report zip, count \
rows as copies of unique items as parse items does, and count the unique items: by Item class \
and Workload; by sender, with the forms addr and Name <addr> read as addr, \
lowercased, and Teams thread ids (19:...) counted apart, never as a person; \
by sender domain; by Conversation name for Teams messages (Item class \
IPM.SkypeTeams.*); and by UTC day, ISO week or month. Domains are mapped \
through identity.domain_aliases in config.json. The filters apply to rows \
before they are counted. A summary goes to standard error.",
        after_help = "\
Examples:
  purview parse profile <zip>
  purview parse profile <zip> --top 10 --bucket week
  purview parse profile <zip> --class IPM.SkypeTeams --merge-local-part --json"
    )]
    Profile(ParseProfileArgs),
}

/// The filters of `parse items` and `parse profile` (`docs/SPEC.md`
/// section 3.5).
#[derive(Debug, Clone, Args)]
struct ItemFilterArgs {
    #[arg(
        long,
        value_name = "DATE",
        value_parser = parse_date,
        help = "Keep rows dated on or after DATE (YYYY-MM-DD, UTC); rows with no Date are left out"
    )]
    since: Option<chrono::NaiveDate>,
    #[arg(
        long,
        value_name = "DATE",
        value_parser = parse_date,
        help = "Keep rows dated on or before DATE (YYYY-MM-DD, UTC); rows with no Date are left out"
    )]
    until: Option<chrono::NaiveDate>,
    #[arg(
        long,
        value_name = "RE",
        help = "Keep rows whose Subject/Title or Conversation name matches the regular expression \
                RE; a Teams message's Subject/Title holds the start of its text"
    )]
    subject_regex: Option<String>,
    #[arg(
        long = "class",
        value_name = "PREFIX",
        help = "Keep rows whose Item class starts with PREFIX, ignoring case, such as IPM.Note"
    )]
    class: Option<String>,
    #[arg(
        long,
        value_name = "ADDR",
        help = "Keep rows sent by ADDR, ignoring case; repeat for any of several"
    )]
    sender: Vec<String>,
    #[arg(
        long,
        value_name = "ADDR",
        help = "Leave out rows sent by ADDR, ignoring case; may be repeated"
    )]
    exclude_sender: Vec<String>,
    #[arg(
        long,
        value_name = "DOMAIN",
        help = "Keep rows whose sender's address is at DOMAIN, ignoring case, such as \
                contoso.example, in ASCII; repeat for any of several. The domain is matched \
                as the report gives it, before identity.domain_aliases. A Teams thread or a \
                list of addresses never matches"
    )]
    sender_domain: Vec<String>,
    #[arg(
        long,
        value_name = "W",
        help = "Keep rows whose Workload is W, ignoring case, such as Exchange"
    )]
    workload: Option<String>,
    #[arg(
        long,
        help = "Also keep Microsoft 365 Copilot conversations (Item class \
                IPM.SkypeTeams.Message.Copilot.*), which a Teams search finds and which are \
                left out and counted by default"
    )]
    include_copilot: bool,
}

#[derive(Debug, Clone, Args)]
struct ParseItemsArgs {
    #[arg(
        value_name = "ZIP",
        help = "An item report zip, or a folder of its files"
    )]
    zip: PathBuf,
    #[arg(
        value_name = "OP",
        help = "With a case id in place of ZIP: the operation whose downloaded report to read"
    )]
    op: Option<String>,
    #[arg(
        long,
        value_name = "ZIP",
        help = "Another item report of the case, read with ZIP as one set; repeatable"
    )]
    also: Vec<PathBuf>,
    #[command(flatten)]
    filters: ItemFilterArgs,
    #[arg(
        long,
        help = "Write JSON Lines, the default; refused with --json or PURVIEW_JSON"
    )]
    jsonl: bool,
    #[arg(
        long,
        help = "With --json, write a document of more than 10000 records, all held in memory"
    )]
    force_buffer: bool,
    #[arg(
        long,
        help = "One record per row, written as it is read, with no deduplication"
    )]
    all_rows: bool,
    #[arg(
        long,
        value_name = "N",
        help = "Stop with TooManyUnique past N unique items (default 2000000)"
    )]
    max_unique: Option<usize>,
}

#[derive(Debug, Clone, Args)]
struct ParseProfileArgs {
    #[arg(
        value_name = "ZIP",
        help = "An item report zip, or a folder of its files"
    )]
    zip: PathBuf,
    #[arg(
        value_name = "OP",
        help = "With a case id in place of ZIP: the operation whose downloaded report to read"
    )]
    op: Option<String>,
    #[arg(
        long,
        value_name = "ZIP",
        help = "Another item report of the case, read with ZIP as one set; repeatable"
    )]
    also: Vec<PathBuf>,
    #[command(flatten)]
    filters: ItemFilterArgs,
    #[arg(
        long,
        value_name = "N",
        help = "List the N senders, domains and Teams conversations with most items (default: \
defaults.top in config.json, else 20)"
    )]
    top: Option<usize>,
    #[arg(
        long,
        value_enum,
        default_value_t = BucketArg::Month,
        help = "Count items by UTC day, ISO week (from Monday) or month"
    )]
    bucket: BucketArg,
    #[arg(
        long,
        help = "Count senders in identity.internal_domains with one local part as one sender"
    )]
    merge_local_part: bool,
    #[arg(
        long,
        value_name = "N",
        help = "Stop with TooManyUnique past N unique items (default 2000000)"
    )]
    max_unique: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum BucketArg {
    Day,
    Week,
    Month,
}

impl From<BucketArg> for crate::report::profile::Bucket {
    fn from(bucket: BucketArg) -> Self {
        match bucket {
            BucketArg::Day => Self::Day,
            BucketArg::Week => Self::Week,
            BucketArg::Month => Self::Month,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum SubTypeArg {
    Primary,
    Archive,
    System,
}

/// `--agreed-term`: a word or phrase the requester has agreed is a name,
/// which the guard then counts as specific for this command
/// (`docs/safety.md`, "Term classification").
#[derive(Debug, Clone, Args)]
struct AgreedArgs {
    #[arg(
        long = "agreed-term",
        value_name = "TEXT",
        help = "A word or phrase, as the query has it, that the requester agrees is a name, so the \
                guard counts it as specific for this command; repeatable. A write shows it in its \
                plan; search create, report and export create also record it in the description"
    )]
    agreed_terms: Vec<String>,
}

impl AgreedArgs {
    /// The terms trimmed and once each; a blank one, or one with a control
    /// or invisible character, is refused without being repeated.
    fn checked(&self) -> Result<Vec<String>> {
        let mut terms: Vec<String> = Vec::new();
        for term in &self.agreed_terms {
            let term = commands::sent_text("--agreed-term", term)?;
            if !terms.iter().any(|seen| seen.eq_ignore_ascii_case(&term)) {
                terms.push(term);
            }
        }
        Ok(terms)
    }
}

/// `--expect-digest` on the write commands that take it through
/// `#[command(flatten)]`; `report` and `export create` declare their own.
#[derive(Debug, Clone, Args)]
struct DigestArgs {
    #[arg(
        long,
        value_name = "SHA256",
        help = "Send only if the plan's digest is this one, from an earlier plan; otherwise exit 3 (a dry run warns)"
    )]
    expect_digest: Option<String>,
}

impl DigestArgs {
    /// The digest checked before sign-in, never repeated in an error.
    fn checked(&self) -> Result<Option<String>> {
        self.expect_digest
            .as_deref()
            .map(|digest| safety::expected_digest("--expect-digest", digest))
            .transpose()
    }
}

/// The query flags, shared with `search create` (`docs/SPEC.md` section
/// 3.5). The groups are ANDed in this order.
#[derive(Debug, Clone, Args)]
struct QueryArgs {
    #[arg(
        long = "term",
        value_name = "TEXT",
        help = "A word or phrase to search for, quoted in the query; repeat for more, all ORed; \
                the group is ANDed with --participant and the other flags"
    )]
    terms: Vec<String>,
    #[arg(
        long = "participant",
        value_name = "ADDR",
        help = "A full address that sent or received the item; repeat for more, all ORed; \
                the group is ANDed with --term and the other flags"
    )]
    participants: Vec<String>,
    #[arg(
        long,
        value_name = "YYYY-MM-DD",
        value_parser = query_date,
        help = "Items sent on or after this date"
    )]
    since: Option<chrono::NaiveDate>,
    #[arg(
        long,
        value_name = "YYYY-MM-DD",
        value_parser = query_date,
        help = "Items sent on or before this date"
    )]
    until: Option<chrono::NaiveDate>,
    #[arg(long, value_enum, help = "Only email, or only Teams messages")]
    kind: Option<KindArg>,
    #[arg(
        long = "exclude-from",
        value_name = "ADDR",
        help = "Leave out items from this full address; repeat for more"
    )]
    exclude_from: Vec<String>,
    #[arg(
        long = "exclude-copilot",
        conflicts_with = "only_copilot",
        help = "Leave out Microsoft 365 Copilot conversations, by item class \
                (NOT itemclass:IPM.SkypeTeams.Message.Copilot*); documented, not yet observed \
                to take effect"
    )]
    exclude_copilot: bool,
    #[arg(
        long = "only-copilot",
        help = "Only Microsoft 365 Copilot conversations, by item class \
                (itemclass:IPM.SkypeTeams.Message.Copilot*); documented, not yet observed to \
                take effect"
    )]
    only_copilot: bool,
    #[command(flatten)]
    agreed: AgreedArgs,
    #[arg(
        long,
        value_name = "KQL",
        conflicts_with_all = [
            "terms", "participants", "since", "until", "kind", "exclude_from", "exclude_copilot",
            "only_copilot",
        ],
        help = "A raw query in the guard's subset of KQL, instead of the flags above"
    )]
    kql: Option<String>,
}

/// A `--since` or `--until` date, in exactly the form the query takes, so
/// that the flags and `--kql` accept the same dates.
fn query_date(text: &str) -> std::result::Result<chrono::NaiveDate, String> {
    crate::kql::lexer::parse_date(text)
        .ok_or_else(|| "expected a date in the form YYYY-MM-DD".to_owned())
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum KindArg {
    Email,
    Teams,
}

impl QueryArgs {
    fn flags(self) -> crate::kql::build::QueryFlags {
        crate::kql::build::QueryFlags {
            terms: self.terms,
            participants: self.participants,
            since: self.since,
            until: self.until,
            kind: self.kind.map(|kind| match kind {
                KindArg::Email => crate::kql::build::Kind::Email,
                KindArg::Teams => crate::kql::build::Kind::Teams,
            }),
            exclude_from: self.exclude_from,
            copilot: match (self.exclude_copilot, self.only_copilot) {
                (true, _) => Some(crate::kql::build::Copilot::Exclude),
                (_, true) => Some(crate::kql::build::Copilot::Only),
                _ => None,
            },
            kql: self.kql,
        }
    }
}

#[derive(Debug, Clone, Args)]
struct AuthArgs {
    #[command(subcommand)]
    command: AuthCommand,
}

#[derive(Debug, Clone, Subcommand)]
enum AuthCommand {
    #[command(
        about = "Sign in and store the Graph and download tokens",
        long_about = "\
Sign in with a device code, or with --browser in the system browser. The \
sign-in asks for the Microsoft Graph eDiscovery permission, then redeems the \
refresh token for the Purview eDiscovery download token. Both tokens go to \
the operating system's credential store.

--browser opens the identity platform's sign-in page and receives the answer \
on a loopback address (http://localhost:<port>/callback), so the browser must \
run on this computer. The app registration needs the public-client redirect \
http://localhost/callback; contrib/create-purview-app.sh adds it.

purview has no app registration of its own. The first sign-in needs \
--client-id and --tenant-id (or PURVIEW_CLIENT_ID and PURVIEW_TENANT_ID); \
both are saved with the account, and a later sign-in reuses them.

If the app has no consent for the download permission, sign-in still \
succeeds with a warning, and downloads fail until 'purview auth refresh' \
succeeds after consent is granted.",
        after_help = "\
Examples:
  purview auth login --client-id <application-client-id> --tenant-id <tenant-id>
  purview auth login --browser
  purview auth login --read-only
  purview auth login --account alex@contoso.example"
    )]
    Login(AuthLogin),
    #[command(
        about = "Redeem the stored refresh token for both resources, with the scopes already held",
        long_about = "\
Redeem the stored refresh token for a new Graph token and a new download \
token, with the scopes already held. It never adds or removes a scope; sign \
in again with 'purview auth login' to change them. It succeeds only if the \
refresh and the credential-store write both succeed.",
        after_help = "\
Examples:
  purview auth refresh
  purview auth refresh --account alex@contoso.example --json"
    )]
    Refresh,
    #[command(
        about = "Check the Graph token and the Purview role with one read",
        long_about = "\
Check the account's Graph token and Purview role with one read of Microsoft \
Graph (the first case in the case list), refreshing the token first if it is \
about to expire. purviewRole is ok when Graph answers, denied when it refuses \
with HTTP 403, and unknown when the read fails any other way. A sign-in that \
no longer works (a refused refresh) is an error, not unknown; run 'purview \
auth login' again.

The download token's expiry comes from the stored credential; the download \
token is never sent.",
        after_help = "\
Examples:
  purview auth status
  purview auth status --account alex@contoso.example --json"
    )]
    Status,
    #[command(
        about = "List the signed-in accounts; * marks the default",
        after_help = "\
Examples:
  purview auth list
  purview auth list --json"
    )]
    List,
    #[command(
        about = "Remove an account's stored tokens and account file",
        after_help = "\
Examples:
  purview auth logout
  purview auth logout --account alex@contoso.example"
    )]
    Logout,
}

#[derive(Debug, Clone, Args)]
struct CaseArgs {
    #[command(subcommand)]
    command: CaseCommand,
}

const CASE_HELP: &str = "A case id, or the case's exact display name";
const SEARCH_HELP: &str = "A search id, or the search's exact display name within the case";

#[derive(Debug, Clone, Subcommand)]
enum CaseCommand {
    #[command(
        about = "List cases, filtered on this computer",
        long_about = "\
List every case the account can see, whatever its status, then filter on this \
computer. Dates are inclusive and compare UTC dates. --mine keeps the cases \
the signed-in account created.",
        after_help = "\
Examples:
  purview case list --status active
  purview case list --name orders --plain --select ID,NAME"
    )]
    List(CaseList),
    #[command(
        about = "Show one case",
        long_about = "\
Show one case. A name must match a case's display name exactly; names are not \
unique, and several matches fail with AmbiguousCase. --json prints Graph's \
record as it came.",
        after_help = "\
Examples:
  purview case get <case>
  purview case get \"Records research - Orders review\" --json"
    )]
    Get {
        #[arg(value_name = "CASE", help = CASE_HELP)]
        case: String,
    },
    #[command(
        about = "Show what a case searched, where, and with what result",
        long_about = "\
Show a read-only record of a case, for handing over with an investigation: \
each search with its query, scope and named sources; the case's estimates, \
item reports and exports; and its custodian, non-custodial data source and \
legal hold lists, each read to the last page. Graph's operation records do \
not name their search, so an operation is put under a search only when its \
report is already downloaded into the data directory and its Summary file \
gives the operation's id as Job ID and the name and query of exactly one \
listed search. Every other operation is listed as not matched, with the \
reason; an estimate, item report or search export with no usable download \
also gets the 'operation get --check' command that downloads its report. \
Coverage that cannot be shown, such as a search's Teams coverage when its \
sources are not verified, is shown as unknown. Nothing is downloaded and \
nothing is changed.

--markdown prints the record as a Markdown document. The command exits 4 \
when a list could not be read to its last page or an operation could not be \
read (ListIncomplete, OperationNotRead), and says why on stderr.",
        after_help = "\
Examples:
  purview case record <case>
  purview case record <case> --markdown > README.md
  purview case record <case> --json --wrap-untrusted"
    )]
    Record {
        #[arg(value_name = "CASE", help = CASE_HELP)]
        case: String,
        #[arg(long, help = "Print the record as a Markdown document")]
        markdown: bool,
    },
    #[command(
        about = "Create an eDiscovery case",
        long_about = "\
Create an eDiscovery case. Its name comes from naming.case_name in \
config.json (by default \"Records research - {topic} {yyyy_mm}\") unless \
--name is given, and its description from naming.case_description, always \
ending with naming.marker. Every case is listed first: if any case, in any \
status, has the name already, nothing is sent (CaseNameInUse), because two \
cases with one name make every later lookup by name ambiguous. With \
--reuse-existing, a single active case with the name is shown instead. \
The case gets no custodians, data sources or holds.

This command changes Purview: it shows a plan and sends it only when \
approved, by --yes or by answering y at a terminal. --dry-run shows the \
plan and sends nothing.",
        after_help = "\
Examples:
  purview case create --topic \"Orders review\" --dry-run
  purview case create --topic \"Orders review\" --requester \"Legal team\" --yes
  purview case create --topic \"Orders review\" --reuse-existing --yes --json"
    )]
    Create(CaseCreateArgs),
    #[command(
        about = "Close a case this tool made, after checking it holds nothing",
        long_about = "\
Close an active case. The case must carry naming.marker in its description \
or have been created by the signed-in account, unless --any-case is given. \
Its custodians, non-custodial data sources and legal holds are each read to \
the last page, and any entry refuses the close (CaseHasHolds); a read that \
fails refuses it too (ClosePrecheckFailed); 'hold release' releases a hold, \
under the rule its plan gives. This tool never reopens a case: reopening is \
done by hand in the Purview portal.

This command changes Purview: it shows a plan and sends it only when \
approved, by --yes or by typing the case name at a terminal. --dry-run shows \
the plan and sends nothing. --wait reads the case until it is closed.",
        after_help = "\
Examples:
  purview case close <case> --dry-run
  purview case close <case> --yes --wait"
    )]
    Close(CaseCloseArgs),
}

#[derive(Debug, Clone, Args)]
struct CaseCloseArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(long, help = "Close a case that is not shown to be one this tool made")]
    any_case: bool,
    #[arg(long, help = "Read the case until it is closed")]
    wait: bool,
    #[arg(
        long,
        value_name = "DUR",
        requires = "wait",
        help = "How long to wait for the case to close, such as 5m (default 15m, at most 24h)"
    )]
    wait_timeout: Option<String>,
    #[arg(
        long,
        value_name = "DUR",
        requires = "wait",
        help = "A fixed interval between reads, at least 5s (default: 10s, then 30s after 2 \
minutes, then 60s after 10)"
    )]
    poll_interval: Option<String>,
    #[command(flatten)]
    digest: DigestArgs,
}

#[derive(Debug, Clone, Args)]
struct CaseCreateArgs {
    #[arg(
        long,
        value_name = "TEXT",
        help = "What the research is about; {topic} in naming.case_name"
    )]
    topic: String,
    #[arg(
        long,
        value_name = "NAME",
        help = "The case's display name, instead of naming.case_name"
    )]
    name: Option<String>,
    #[arg(
        long,
        value_name = "TEXT",
        help = "Who asked for the research; {requester} in naming.case_description \
(default: the signed-in account)"
    )]
    requester: Option<String>,
    #[arg(
        long,
        value_name = "TEXT",
        help = "The case's description, instead of naming.case_description; \
naming.marker is added to it"
    )]
    description: Option<String>,
    #[arg(
        long,
        help = "If a single active case has the name already, show it and send nothing"
    )]
    reuse_existing: bool,
    #[command(flatten)]
    digest: DigestArgs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum CaseStatusArg {
    Active,
    Closing,
    Closed,
    All,
}

#[derive(Debug, Clone, Args)]
struct CaseList {
    #[arg(
        long,
        value_enum,
        default_value = "all",
        help = "Keep cases in this status"
    )]
    status: CaseStatusArg,
    #[arg(
        long,
        value_name = "SUBSTR",
        help = "Keep cases whose display name contains SUBSTR, ignoring case"
    )]
    name: Option<String>,
    #[arg(
        long,
        value_name = "DATE",
        value_parser = parse_date,
        help = "Keep cases created on or before DATE (YYYY-MM-DD, UTC)"
    )]
    created_before: Option<chrono::NaiveDate>,
    #[arg(
        long,
        value_name = "DATE",
        value_parser = parse_date,
        help = "Keep cases created on or after DATE (YYYY-MM-DD, UTC)"
    )]
    created_after: Option<chrono::NaiveDate>,
    #[arg(long, help = "Keep cases the signed-in account created")]
    mine: bool,
}

/// A whole number above zero, for `--max-items`.
fn positive_count(text: &str) -> std::result::Result<u64, String> {
    text.trim()
        .parse::<u64>()
        .ok()
        .filter(|count| *count > 0)
        .ok_or_else(|| "expected a whole number above zero".to_owned())
}

/// A size such as `500MiB` or `2GiB`, for `--max-size`.
fn size_value(text: &str) -> std::result::Result<u64, String> {
    crate::download::parse_size(text)
        .filter(|size| *size > 0)
        .ok_or_else(|| "expected a size such as 500MiB or 2GiB".to_owned())
}

fn parse_date(text: &str) -> std::result::Result<chrono::NaiveDate, String> {
    chrono::NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d")
        // The value is not repeated, as in every argument error.
        .map_err(|_| "expected a date in the form YYYY-MM-DD".to_owned())
}

#[derive(Debug, Clone, Args)]
struct HoldArgs {
    #[command(subcommand)]
    command: HoldCommand,
}

#[derive(Debug, Clone, Subcommand)]
enum HoldCommand {
    #[command(
        about = "List the hold policies in a case",
        long_about = "\
List every hold policy in a case, read to the last page, then each read by \
its id, since the case's list gives no hold's status or query: its id, name, \
status, whether it is enabled, its created date, whether its description \
holds naming.marker (for information only) and its query, or (all content) \
when it has none. A list that stops before its last page exits 4 with the \
entries read. A hold that cannot be read by its id shows ? and (unread) and \
exits 4 (HoldNotRead).",
        after_help = "\
Examples:
  purview hold list <case>
  purview hold list <case> --json"
    )]
    List {
        #[arg(value_name = "CASE", help = CASE_HELP)]
        case: String,
    },
    #[command(
        about = "Show one hold policy, with its sources, scope and state",
        long_about = "\
Show one hold policy: the policy, read by its id, and its user and site \
sources, each read to the last page. --hold-id matches a policy's id only, \
never a name; <hold> matches one policy's id or one policy's exact display \
name. Either way the hold is found in the case's full hold list first.

--json prints Graph's record with the two source lists added under Graph's \
names, and scope (what the hold covers, as read, or null with scopeReason), \
sourceCheck (when the description holds the hold's intended list) and \
effective with effectiveReasons. effective is the policy's own report, not \
what each workload has done: a hold can take up to 24 hours to apply.",
        after_help = "\
Examples:
  purview hold get <case> --hold-id <id>
  purview hold get <case> <hold> --json"
    )]
    Get {
        #[arg(value_name = "CASE", help = CASE_HELP)]
        case: String,
        #[arg(
            value_name = "HOLD",
            help = "A hold id, or the hold's exact display name within the case",
            required_unless_present = "hold_id",
            conflicts_with = "hold_id"
        )]
        hold: Option<String>,
        #[arg(
            long = "hold-id",
            value_name = "ID",
            help = "The hold's id; matches ids only, never a name"
        )]
        hold_id: Option<String>,
    },
    #[command(
        about = "Place a preservation hold on named mailboxes, OneDrives and sites",
        long_about = "\
Place one hold policy in an active case, then add each named source to it, \
one request each, under one approval: each --person's mailbox (with \
--with-onedrive their OneDrive too), each --team's group mailbox, and each \
--site. People are looked up in the directory (User.Read.All), teams too \
(GroupMember.Read.All); a --site is checked for its form only and must name a \
site's root, since a hold on a subsite is placed on its parent site. A --team \
needs at least one --site, as the team's files are in its SharePoint site; \
the tool does not check that the site is the team's. Whether Graph accepts a \
site, OneDrive or group mailbox on a hold is not yet checked against the \
service, and the result exits 4 when a source does not read present. Without \
query flags the hold keeps all content in \
its sources, including items users delete, until it is released. With them \
it keeps what the query matches; Microsoft clears content that does not match \
every seven to fourteen days, except where more than five holds apply, and \
always keeps partially indexed items. The query is parsed as for a search; \
the guard's generic-query refusal does not apply, and itemclass: and \
NEAR(n=N) are refused. A hold with a --site or --with-onedrive source takes \
only --term and --kql, and refuses date>= and date<= in --kql.

The case's holds are listed first, and a name one of them has is refused \
(HoldNameInUse); a name a hold in another case has is refused by Graph (HTTP \
409), also as HoldNameInUse, and nothing is created. The name comes from \
naming.hold_name unless --name is given; the description from \
naming.hold_description unless --description is given, with naming.marker \
and the hold's intended list (and its query's SHA-256) added. Approval needs \
the case's display name typed at a terminal, or --yes. A hold may take up to \
24 hours to apply: the result reads it once, and exits 0 only when nothing \
reads as failed.",
        after_help = "\
Examples:
  purview hold create <case> --person alex@contoso.example --dry-run
  purview hold create <case> --person alex@contoso.example --person sam@contoso.example \\
    --name \"Hold orders dispute\" --requester legal@contoso.example --yes
  purview hold create <case> --person alex@contoso.example --since 2025-01-01 \\
    --participant kim@fabrikam.example --dry-run
  purview hold create <case> --person alex@contoso.example --with-onedrive \\
    --team orders@contoso.example --site https://contoso.sharepoint.example/sites/orders --dry-run"
    )]
    Create(HoldCreateArgs),
    #[command(about = "Add a missing source to a hold this tool placed")]
    Source(HoldSourceArgs),
    #[command(
        about = "Release one hold policy, after checking what it holds",
        long_about = "\
Delete one hold policy in an active case, which releases every mailbox and \
site in it. The hold is named by --hold-id only, never by a name, and found in \
the case's full hold list. The policy and its user and site sources are each \
read to the last page; a read that fails or stops early refuses \
(HoldPrecheckFailed), as does a scope that cannot be established \
(HoldScopeUnverified). Any hold in an active case may be released; \
naming.marker is shown for information only. The plan shows the whole scope, \
the hold's query against the list of intended sources in its description, and \
a warning whenever the case holds another hold: never release a hold before a \
replacement is verified.

The plan's digest covers the hold as read. Approval needs the hold's display \
name typed at a terminal (its id when the name shows as nothing). --yes, or \
PURVIEW_YES=true, approves only together with --expect-digest and the digest \
of a plan shown first, at a terminal or not; without it the command exits 3 \
(ConfirmationRequired). The case, the policy and its sources are read again \
after approval, and any change in the hold's name, description, query, \
enabled state or sources refuses (HoldChanged). The request is sent once. \
--wait reads the policy until it can no longer be read by its id \
(policyGone), which does not show that each workload has removed the hold. \
Content may be permanently deleted once no hold keeps it, and this tool \
cannot undo the release.",
        after_help = "\
Examples:
  purview hold release <case> --hold-id <id> --dry-run
  purview hold release <case> --hold-id <id> --yes --expect-digest <sha256> --wait"
    )]
    Release(HoldReleaseArgs),
}

#[derive(Debug, Clone, Args)]
struct HoldCreateArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(
        long = "person",
        value_name = "ADDRESS",
        help = "Hold this person's mailbox (repeatable); looked up in the directory by mail, then \
by sign-in name; a person whose account was deleted is not found, and a hold on their inactive \
mailbox is placed in the Purview portal"
    )]
    persons: Vec<String>,
    #[arg(
        long = "team",
        value_name = "TEAM",
        help = "Hold this team's group mailbox, by group object id or mail address (repeatable); \
needs at least one --site, since the team's files are in its SharePoint site"
    )]
    teams: Vec<String>,
    #[arg(
        long,
        help = "Also hold each --person's OneDrive, its URL looked up in the directory (mySite)"
    )]
    with_onedrive: bool,
    #[arg(
        long = "site",
        value_name = "URL",
        help = "Hold this SharePoint site (repeatable): a site's root, https://<host>/sites/<name> \
or /teams/<name>; a subsite is refused"
    )]
    sites: Vec<String>,
    #[arg(
        long,
        value_name = "NAME",
        help = "The hold's display name, instead of naming.hold_name; unique across the tenant"
    )]
    name: Option<String>,
    #[arg(
        long,
        value_name = "TEXT",
        help = "The hold's description, instead of naming.hold_description; naming.marker and \
the hold list are added to it"
    )]
    description: Option<String>,
    #[arg(
        long,
        value_name = "TEXT",
        help = "Who asked for the hold, for {requester} in naming.hold_description"
    )]
    requester: Option<String>,
    #[command(flatten)]
    query: HoldQueryArgs,
    #[command(flatten)]
    digest: DigestArgs,
}

/// The query flags of `hold create`: those of `search create` without
/// `--exclude-copilot`, `--only-copilot`, `--allow-generic` and
/// `--agreed-term` (`docs/SPEC.md` section 3.5).
#[derive(Debug, Clone, Args)]
struct HoldQueryArgs {
    #[arg(
        long = "term",
        value_name = "TEXT",
        help = "Hold only items with this word or phrase; repeat for more, all ORed; the group is \
ANDed with the other flags"
    )]
    terms: Vec<String>,
    #[arg(
        long = "participant",
        value_name = "ADDR",
        help = "Hold only items this full address sent or received; repeat for more, all ORed"
    )]
    participants: Vec<String>,
    #[arg(
        long,
        value_name = "YYYY-MM-DD",
        value_parser = query_date,
        help = "Hold only items sent on or after this date"
    )]
    since: Option<chrono::NaiveDate>,
    #[arg(
        long,
        value_name = "YYYY-MM-DD",
        value_parser = query_date,
        help = "Hold only items sent on or before this date"
    )]
    until: Option<chrono::NaiveDate>,
    #[arg(long, value_enum, help = "Hold only email, or only Teams messages")]
    kind: Option<KindArg>,
    #[arg(
        long = "exclude-from",
        value_name = "ADDR",
        help = "Leave out items from this full address; repeat for more"
    )]
    exclude_from: Vec<String>,
    #[arg(
        long,
        value_name = "KQL",
        conflicts_with_all = ["terms", "participants", "since", "until", "kind", "exclude_from"],
        help = "A raw query in the guard's subset of KQL, instead of the flags above; \
itemclass: is refused"
    )]
    kql: Option<String>,
}

impl HoldQueryArgs {
    /// The flags given that build mail-only restrictions, in the order of
    /// `hold_write::MAIL_ONLY_FLAGS`.
    fn mail_flags(&self) -> Vec<&'static str> {
        let given = [
            !self.participants.is_empty(),
            !self.exclude_from.is_empty(),
            self.kind.is_some(),
            self.since.is_some(),
            self.until.is_some(),
        ];
        commands::hold_write::MAIL_ONLY_FLAGS
            .into_iter()
            .zip(given)
            .filter_map(|(flag, given)| given.then_some(flag))
            .collect()
    }

    /// The query the flags build, or `None` when none is given: a hold of
    /// all content. `--kql` is checked strictly (`KqlText::Strict`).
    fn built(self) -> Result<Option<String>> {
        let flags = checked_query_flags(
            crate::kql::build::QueryFlags {
                terms: self.terms,
                participants: self.participants,
                since: self.since,
                until: self.until,
                kind: self.kind.map(|kind| match kind {
                    KindArg::Email => crate::kql::build::Kind::Email,
                    KindArg::Teams => crate::kql::build::Kind::Teams,
                }),
                exclude_from: self.exclude_from,
                copilot: None,
                kql: self.kql,
            },
            KqlText::Strict,
        )?;
        if flags.kql.is_none() && flags.is_empty() {
            return Ok(None);
        }
        built_query(&flags).map(Some)
    }
}

/// How a write command checks `--kql` as text sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KqlText {
    /// No control or invisible character, a tab or line break included:
    /// `hold create`, whose create's answer must echo the query byte for
    /// byte (`docs/SPEC.md` section 6.10).
    Strict,
    /// Tabs and line breaks allowed, since the guard's parser reads them as
    /// separators between tokens: `search create`, which sends a query of
    /// several lines as given (`docs/SPEC.md` section 3.5).
    Separators,
}

/// The query flags of a write command, checked as text sent before
/// `kql::build` trims them: each raw `--term`, `--participant` and
/// `--exclude-from` value is refused when it holds a control or invisible
/// character, naming the flag and position, so that one at either end is
/// refused rather than dropped. `--kql` is checked as `kql_text` says and
/// trimmed. No message repeats a value.
fn checked_query_flags(
    mut flags: crate::kql::build::QueryFlags,
    kql_text: KqlText,
) -> Result<crate::kql::build::QueryFlags> {
    for (flag, values) in [
        ("--term", &flags.terms),
        ("--participant", &flags.participants),
        ("--exclude-from", &flags.exclude_from),
    ] {
        for (index, value) in values.iter().enumerate() {
            let what = format!("{flag} #{}", index + 1);
            commands::check_sent_text(&what, value)?;
            commands::check_query_shown(&what, value)?;
        }
    }
    flags.kql = flags
        .kql
        .map(|kql| match kql_text {
            KqlText::Strict => commands::sent_text("--kql", &kql),
            KqlText::Separators => commands::sent_query_text("--kql", &kql),
        })
        .transpose()?;
    if let Some(kql) = &flags.kql {
        commands::check_query_shown("--kql", kql)?;
    }
    Ok(flags)
}

/// The query of flags that `checked_query_flags` passed. A query built
/// from the flags other than `--kql` is checked as text sent too, naming
/// those flags.
fn built_query(flags: &crate::kql::build::QueryFlags) -> Result<String> {
    let query = crate::kql::build::build(flags)?;
    if flags.kql.is_none() {
        let what = "the query built from --term, --participant and the other query flags";
        commands::check_sent_text(what, &query)?;
        commands::check_query_shown(what, &query)?;
    }
    Ok(query)
}

#[derive(Debug, Clone, Args)]
struct HoldReleaseArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(
        long = "hold-id",
        value_name = "ID",
        help = "The hold's id; matches ids only, never a name"
    )]
    hold_id: String,
    #[arg(
        long,
        help = "Read the policy until it can no longer be read by its id"
    )]
    wait: bool,
    #[arg(
        long,
        value_name = "DUR",
        requires = "wait",
        help = "How long to wait for the policy to go, such as 5m (default 15m, at most 24h)"
    )]
    wait_timeout: Option<String>,
    #[arg(
        long,
        value_name = "DUR",
        requires = "wait",
        help = "A fixed interval between reads, at least 5s (default: 10s, then 30s after 2 \
minutes, then 60s after 10)"
    )]
    poll_interval: Option<String>,
    #[command(flatten)]
    digest: DigestArgs,
}

#[derive(Debug, Clone, Args)]
struct HoldSourceArgs {
    #[command(subcommand)]
    command: HoldSourceCommand,
}

#[derive(Debug, Clone, Subcommand)]
enum HoldSourceCommand {
    #[command(
        about = "Add one missing source of a hold's intended list",
        long_about = "\
Add one source to a hold that 'hold create' placed, when a complete read of \
the hold's sources shows it absent: a person's mailbox, with --onedrive their \
OneDrive (looked up in the directory), a team's group mailbox, or a site's \
root. The source must be in the hold list in the hold's description, with \
the address or URL the directory still gives; the hold must be enabled, and \
its query must still be the one its list records. The hold is named by \
--hold-id only, which never matches a name. The case, the hold, its sources \
and the person or team are read again after approval: a case no longer \
active, or any change, refuses (HoldChanged). This command changes \
Purview: approval needs the case's display name typed at a terminal, or \
--yes; --dry-run shows the plan and sends nothing.",
        after_help = "\
Examples:
  purview hold source add <case> --hold-id <id> --person alex@contoso.example --dry-run
  purview hold source add <case> --hold-id <id> --person alex@contoso.example --yes
  purview hold source add <case> --hold-id <id> --person alex@contoso.example --onedrive --dry-run
  purview hold source add <case> --hold-id <id> \\
    --site https://contoso.sharepoint.example/sites/orders --dry-run"
    )]
    Add(HoldSourceAddArgs),
}

#[derive(Debug, Clone, Args)]
struct HoldSourceAddArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(
        long = "hold-id",
        value_name = "ID",
        help = "The hold's id; matches ids only, never a name"
    )]
    hold_id: String,
    #[arg(
        long,
        value_name = "ADDRESS",
        help = "The person whose mailbox, or with --onedrive whose OneDrive, to add, as the hold \
list holds it"
    )]
    person: Option<String>,
    #[arg(
        long,
        requires = "person",
        help = "Add the person's OneDrive, looked up in the directory, instead of their mailbox"
    )]
    onedrive: bool,
    #[arg(
        long,
        value_name = "TEAM",
        conflicts_with = "onedrive",
        help = "The team whose group mailbox to add, by object id or mail address"
    )]
    team: Option<String>,
    #[arg(
        long,
        value_name = "URL",
        help = "The SharePoint site to add, as the hold list holds it"
    )]
    site: Option<String>,
    #[command(flatten)]
    digest: DigestArgs,
}

#[derive(Debug, Clone, Args)]
struct ReviewSetArgs {
    #[command(subcommand)]
    command: ReviewSetCommand,
}

#[derive(Debug, Clone, Subcommand)]
enum ReviewSetCommand {
    #[command(
        about = "List the review sets in a case",
        long_about = "\
List every review set in a case, read to the last page: its id, name, \
created date and whether its description holds naming.marker (for \
information only). A list that stops before its last page exits 4 with the \
entries read.",
        after_help = "\
Examples:
  purview review-set list <case>
  purview review-set list <case> --json"
    )]
    List {
        #[arg(value_name = "CASE", help = CASE_HELP)]
        case: String,
    },
    #[command(
        about = "Show one review set, with its saved queries",
        long_about = "\
Show one review set: the set, read by its id, and its saved queries, read to \
the last page. --review-set-id matches a review set's id only, never a name; \
<review-set> matches one review set's id or one review set's exact display \
name. Either way the review set is found in the case's full review-set list \
first.

--json prints Graph's record with the saved queries added as queries; a \
queries list that cannot be read to its last page is a warning and is left \
out.",
        after_help = "\
Examples:
  purview review-set get <case> --review-set-id <id>
  purview review-set get <case> <review-set> --json"
    )]
    Get {
        #[arg(value_name = "CASE", help = CASE_HELP)]
        case: String,
        #[arg(
            value_name = "REVIEW_SET",
            help = "A review set id, or the review set's exact display name within the case",
            required_unless_present = "review_set_id",
            conflicts_with = "review_set_id"
        )]
        review_set: Option<String>,
        #[arg(
            long = "review-set-id",
            value_name = "ID",
            help = "The review set's id; matches ids only, never a name"
        )]
        review_set_id: Option<String>,
    },
    #[command(
        about = "Create an empty review set in a case",
        long_about = "\
Create an empty review set in an active case. --name is required, at most \
64 characters; the case's review sets are listed to the last page first, and \
a review set with the exact name already refuses (ReviewSetNameInUse). \
naming.marker in config.json is added to the description. Purview says a \
review set cannot be deleted from its case. Graph's own message about the \
request is not shown, since it can repeat the name or description sent. This \
command changes Purview: it shows a plan and sends it only when approved, by \
--yes or by answering y at a terminal; --dry-run shows the plan and sends \
nothing.",
        after_help = "\
Examples:
  purview review-set create <case> --name \"Orders API review\" --dry-run
  purview review-set create <case> --name \"Orders API review\" --yes --json"
    )]
    Create(ReviewSetCreateArgs),
    #[command(
        about = "Copy a search's results into a review set",
        long_about = "\
Add a search's results to a review set, named by --review-set-id only. The \
case must be active. The search gets the same checks as for report: every \
tenant mailbox with no sources, or named sources equal to its intended list, \
a query that passes the guard (--allow-generic with --reason overrides a \
query that is not narrowed), and a latest estimate whose size, times \
volume.size_factor_teams_context when Teams context is on and the query can \
match Teams items, is within volume.max_export_size, else --allow-large \
with --reason. --include-partially-indexed adds partially indexed items, \
and the size compared then adds the estimate's unindexedItemsSize; an \
estimate without it is refused (VolumeUnchecked) unless --allow-large. \
Choose Teams context with exactly one of --teams-context and \
--no-teams-context. An add to a review set in the case not yet finished may \
be a duplicate, and needs --allow-concurrent, or --after-running to wait for \
it.

Items cannot be removed from a review set, and the review set cannot be \
deleted, so approval needs the review set's display name typed at a \
terminal, or --yes. After approval the case, the review set, the search and \
its latest estimate are read again, and a change refuses (ReviewSetChanged, \
SearchChanged). The add is then polled to its end. Graph does not show which \
review set and search an add used, so the tool checks the operation its own \
request's Location header names: its action, its creator (the signed-in \
account), its creation time, its options and any review set or search Graph \
does give; anything else exits 1 (UnexpectedLocation) with nothing \
downloaded. Graph's own message about the request is not shown, since it can \
quote the review set's or the search's name. An operation that was in the case's operation list when the tool last read \
it before sending is never taken for the request's (UnexpectedLocation). One that ended failed or submissionFailed and lacks \
a value the check compares is reported as that failed operation (exit 4, \
verified: false, nothing downloaded): the tool could not confirm it is the \
one this request started, so check 'operation list' before sending again. The result says \
relationships: unread when Graph gave no review set or search to compare, or \
gave an id that may be the one sent in another form (the same GUID without \
hyphens, say), which the tool cannot confirm. The add's report files are downloaded into the \
data directory (or --out) and not read: collection stays unchecked. A run stopped while \
--after-running waited sent nothing: run the command again. One stopped \
after the request was sent resumes with 'operation get --wait --check', and \
one stopped during the download with 'operation get --check'.",
        after_help = "\
Examples:
  purview review-set add <case> --review-set-id <id> <search> --no-teams-context --dry-run
  purview review-set add <case> --review-set-id <id> <search> --teams-context --yes --json"
    )]
    Add(ReviewSetAddArgs),
    #[command(
        about = "Export what a review set holds, downloading its report files only",
        long_about = "\
Export a review set, named by --review-set-id only, under the output name \
--name. The case must be active. naming.marker in config.json is added to \
the description. The export collects the original files (exportOptions \
originalFiles) in the structure --format gives: msg (the default) or pst. \
An add to a review set in the case that is not yet finished refuses the \
plan (ReviewSetFilling), since what the set holds may still be changing; \
an unfinished add whose review set Graph does not show counts too, one \
that Graph shows to be to another review set does not, and \
--allow-concurrent does not override it. Another export of a \
review set that is not yet finished refuses the plan (ConcurrentOperation) \
unless --allow-concurrent. --after-running waits for those that block. Graph gives no \
count of a review set's items, so the plan lists the case's finished adds \
for you to judge by. This command changes Purview: it shows a plan and \
sends it only when approved, by --yes or by answering y at a terminal; \
--dry-run shows the plan and sends nothing. After approval the case, the \
review set and the case's operations are read again, and a change refuses \
(ReviewSetChanged, ReviewSetFilling, ConcurrentOperation). The export is \
then polled to its end. The tool checks the operation its own request's \
Location header names: its action, its output name, its creator (the \
signed-in account), its creation time and the review set when Graph gives \
one; anything else exits 1 (UnexpectedLocation) with nothing downloaded. \
Graph's own message about the request is not shown, since it can quote the \
output name or description sent. An operation that was in the case's operation list when the tool last read \
it before sending is never taken for the request's (UnexpectedLocation). One that ended failed or submissionFailed and lacks \
a value the check compares is reported as that failed operation (exit 4, \
verified: false, nothing downloaded): the tool could not confirm it is the \
one this request started, so check 'operation list' before sending again. The result says \
relationships: unread when Graph gave no review set to compare, or gave an \
id that may be the one sent in another form (the same GUID without hyphens, \
say), which the tool cannot confirm. Only the export's report files \
(Reports-*) are downloaded, into the data directory (or --out), and not \
read: collection stays unchecked. When the export has content parts \
(Items.* and PSTs.*), they are not downloaded and, unless --no-download \
is given, the command exits 4 with ItemsNotDownloaded and the 'purview \
download' command that fetches them. A run stopped while \
--after-running waited sent nothing: run the command again. One stopped \
after the request was sent resumes with 'operation get --wait --check', and \
one stopped during the download with 'operation get --check'.",
        after_help = "\
Examples:
  purview review-set export <case> --review-set-id <id> --name \"orders set export\" --dry-run
  purview review-set export <case> --review-set-id <id> --name \"orders set export\" --yes --json"
    )]
    Export(ReviewSetExportArgs),
}

#[derive(Debug, Clone, Args)]
struct ReviewSetExportArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(
        long = "review-set-id",
        value_name = "ID",
        help = "The review set's id; matches ids only, never a name"
    )]
    review_set_id: String,
    #[arg(
        long,
        value_name = "OUTPUT",
        help = "The export's output name, which names its files"
    )]
    name: String,
    #[arg(
        long,
        value_name = "TEXT",
        help = "The export's description; naming.marker is added to it"
    )]
    description: Option<String>,
    #[arg(
        long,
        value_enum,
        value_name = "FORMAT",
        default_value_t = FormatArg::Msg,
        help = "msg (the default) for one file per item, or pst for mail and Teams messages in \
.pst files"
    )]
    format: FormatArg,
    #[arg(
        long,
        help = "Run even though another export of a review set in the case is not yet finished \
and may be a duplicate; an unfinished add still refuses"
    )]
    allow_concurrent: bool,
    #[arg(
        long,
        conflicts_with_all = ["allow_concurrent", "no_wait"],
        help = "Wait for the unfinished exports and adds that would block the plan to finish, \
then plan and ask as usual"
    )]
    after_running: bool,
    #[arg(
        long,
        help = "Submit the export and stop, printing the commands that carry on"
    )]
    no_wait: bool,
    #[arg(
        long,
        help = "Wait for the export, but do not download its report files"
    )]
    no_download: bool,
    #[arg(
        long,
        value_name = "DUR",
        conflicts_with = "no_wait",
        help = "How long to wait for the export, such as 30m or 2h (default 2h, at most 24h)"
    )]
    wait_timeout: Option<String>,
    #[arg(
        long,
        value_name = "DUR",
        conflicts_with = "no_wait",
        help = "A fixed interval between reads, at least 5s (default: 10s, then 30s after 2 \
minutes, then 60s after 10)"
    )]
    poll_interval: Option<String>,
    #[arg(
        long,
        value_name = "DIR",
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Write the export's report files here instead of the data directory"
    )]
    out: Option<String>,
    #[command(flatten)]
    digest: DigestArgs,
}

#[derive(Debug, Clone, Args)]
struct ReviewSetCreateArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(
        long,
        value_name = "NAME",
        help = "The review set's name, at most 64 characters"
    )]
    name: String,
    #[arg(
        long,
        value_name = "TEXT",
        help = "The review set's description; naming.marker is added to it"
    )]
    description: Option<String>,
    #[command(flatten)]
    digest: DigestArgs,
}

#[derive(Debug, Clone, Args)]
#[command(group(clap::ArgGroup::new("overrides").multiple(true).args(["allow_generic", "allow_large"])))]
struct ReviewSetAddArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(
        long = "review-set-id",
        value_name = "ID",
        help = "The review set's id; matches ids only, never a name"
    )]
    review_set_id: String,
    #[arg(value_name = "SEARCH", help = SEARCH_HELP)]
    search: String,
    #[arg(
        long,
        help = "Include the messages around each Teams hit; this or --no-teams-context is required"
    )]
    teams_context: bool,
    #[arg(
        long,
        help = "Leave out the messages around each Teams hit; this or --teams-context is required"
    )]
    no_teams_context: bool,
    #[arg(
        long,
        help = "Add the search's partially indexed items too; the size compared includes them"
    )]
    include_partially_indexed: bool,
    #[arg(
        long,
        requires = "reason",
        help = "Run even though the guard finds the search's query not narrowed; needs --reason"
    )]
    allow_generic: bool,
    #[arg(
        long,
        requires = "reason",
        help = "Run even though the latest estimate passes volume.max_export_size, or cannot be \
compared with it; needs --reason"
    )]
    allow_large: bool,
    #[arg(
        long,
        value_name = "TEXT",
        requires = "overrides",
        help = "Why the override is needed; shown in the plan"
    )]
    reason: Option<String>,
    #[command(flatten)]
    agreed: AgreedArgs,
    #[arg(
        long,
        help = "Run even though an add to a review set in the case is not yet finished and may be \
a duplicate"
    )]
    allow_concurrent: bool,
    #[arg(
        long,
        conflicts_with_all = ["allow_concurrent", "no_wait"],
        help = "Wait for the case's unfinished adds to review sets to finish, then plan and ask as \
usual"
    )]
    after_running: bool,
    #[arg(
        long,
        help = "Submit the add and stop, printing the commands that carry on"
    )]
    no_wait: bool,
    #[arg(long, help = "Wait for the add, but do not download its report files")]
    no_download: bool,
    #[arg(
        long,
        value_name = "DUR",
        conflicts_with = "no_wait",
        help = "How long to wait for the add, such as 30m or 2h (default 2h, at most 24h)"
    )]
    wait_timeout: Option<String>,
    #[arg(
        long,
        value_name = "DUR",
        conflicts_with = "no_wait",
        help = "A fixed interval between reads, at least 5s (default: 10s, then 30s after 2 \
minutes, then 60s after 10)"
    )]
    poll_interval: Option<String>,
    #[arg(
        long,
        value_name = "DIR",
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Write the add's report files here instead of the data directory"
    )]
    out: Option<String>,
    #[command(flatten)]
    digest: DigestArgs,
}

#[derive(Debug, Clone, Args)]
struct SearchArgs {
    #[command(subcommand)]
    command: SearchCommand,
}

#[derive(Debug, Clone, Subcommand)]
enum SearchCommand {
    #[command(
        about = "List the searches in a case",
        after_help = "\
Examples:
  purview search list <case>
  purview search list <case> --json"
    )]
    List {
        #[arg(value_name = "CASE", help = CASE_HELP)]
        case: String,
    },
    #[command(
        about = "Show one search, with its query, scope and sources",
        long_about = "\
Show one search: its query, its data source scope, and its custodian, \
non-custodial and additional sources, which an action on the search would \
also collect from. --json prints Graph's record, with the three source lists \
added under Graph's names for them.",
        after_help = "\
Examples:
  purview search get <case> <search>
  purview search get <case> <search> --json"
    )]
    Get {
        #[arg(value_name = "CASE", help = CASE_HELP)]
        case: String,
        #[arg(value_name = "SEARCH", help = SEARCH_HELP)]
        search: String,
    },
    #[command(
        about = "Create a search over every tenant mailbox, or named people, teams and sites, in a case",
        long_about = "\
Create a search in an active case, over every mailbox in the tenant \
(email and Teams chats; posts in standard Teams channels are not found, and \
field checks also missed a shared-channel post and a new private-channel post, \
and returned an older private-channel post only from some people's mailboxes), \
or with --person or --team over the named sources only. The query is built from the \
query flags, or taken from --kql, and checked by the guard against generic \
tenant-wide searches before sign-in, as 'purview kql' checks it: every \
branch must be narrowed by a specific term or by participants: on a full \
address. --allow-generic with --reason overrides a query that is not \
narrowed, and the reason is recorded in the search's description. The \
case's searches are listed first, and a name one of them has is refused \
(SearchNameInUse). The description comes from naming.search_description \
unless --description is given, and always ends with naming.marker.

Creating a search runs nothing: an estimate, report or export does. The \
search gets no custodians, data sources or holds. This command changes \
Purview: it shows a plan and sends it only when approved, by --yes or by \
answering y at a terminal. --dry-run shows the plan and sends nothing.

With --person (repeatable), each address is looked up in the directory \
(which needs User.Read.All) to search that person's \
mailbox. --team (repeatable) selects a team's group mailbox by id or mail \
(GroupMember.Read.All) for the posts of the channels that team hosts. \
--with-onedrive adds each \
person's OneDrive and --site adds a SharePoint site. The \
search is created, then each source is added with one request, under one \
approval; the intended list is written into the description. On a search \
over named sources the guard's generic-term rule does not apply. A source \
cannot be removed from a search through Graph.",
        after_help = "\
Examples:
  purview search create <case> --name orders-api-mail --term orders-api \\
    --participant alex@contoso.example --since 2025-01-01 --dry-run
  purview search create <case> --name orders-api-mail \\
    --kql '\"orders-api\" AND participants:alex@contoso.example' --yes
  purview search create <case> --name alex-sam-orders --term orders \\
    --person alex@contoso.example --person sam@contoso.example --with-onedrive \\
    --site https://contoso.sharepoint.example/sites/orders --dry-run"
    )]
    Create(SearchCreateArgs),
    #[command(about = "Add a missing source to a search over named sources")]
    Source(SourceArgs),
}

#[derive(Debug, Clone, Args)]
struct SearchCreateArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(
        long,
        value_name = "NAME",
        help = "The search's display name, which no other search in the case may have"
    )]
    name: String,
    #[command(flatten)]
    query: QueryArgs,
    #[arg(
        long,
        value_name = "TEXT",
        help = "The search's description, instead of naming.search_description; \
naming.marker is added to it"
    )]
    description: Option<String>,
    #[arg(
        long,
        requires = "reason",
        help = "Create the search even though the guard finds the query not narrowed; \
needs --reason"
    )]
    allow_generic: bool,
    #[arg(
        long,
        value_name = "TEXT",
        requires = "allow_generic",
        help = "Why a query that is not narrowed is needed; recorded in the description"
    )]
    reason: Option<String>,
    #[arg(
        long = "person",
        value_name = "ADDRESS",
        help = "Search this person's mailbox instead of every mailbox (repeatable); looked up \
in the directory by mail, then by sign-in name; a person whose account was deleted is not \
found, and their inactive mailbox is searched in the Purview portal"
    )]
    persons: Vec<String>,
    #[arg(
        long = "team",
        value_name = "TEAM",
        help = "Search this team’s group mailbox by object id or mail address (repeatable)"
    )]
    teams: Vec<String>,
    #[arg(
        long,
        help = "Also search each --person's OneDrive, its URL looked up in the directory"
    )]
    with_onedrive: bool,
    #[arg(
        long = "site",
        value_name = "URL",
        help = "Also search this SharePoint site (repeatable); needs at least one --person or --team"
    )]
    sites: Vec<String>,
    #[command(flatten)]
    digest: DigestArgs,
}

#[derive(Debug, Clone, Args)]
struct SourceArgs {
    #[command(subcommand)]
    command: SourceCommand,
}

#[derive(Debug, Clone, Subcommand)]
enum SourceCommand {
    #[command(
        about = "Add one missing source of a search's intended list",
        long_about = "\
Add one source to a search that 'search create' made with --person or --team, when a \
complete read shows it missing: a person's mailbox, with --onedrive their \
OneDrive (looked up in the directory), a team's group mailbox, or a site. The source must be in the \
intended list in the search's description, and must not be present already. \
This command changes Purview: it shows a plan and sends it only when \
approved, by --yes or by answering y at a terminal. --dry-run shows the plan \
and sends nothing. A source cannot be removed from a search through Graph.",
        after_help = "\
Examples:
  purview search source add <case> <search> --person alex@contoso.example --dry-run
  purview search source add <case> <search> --person alex@contoso.example --onedrive --yes
  purview search source add <case> <search> --site https://contoso.sharepoint.example/sites/orders --yes"
    )]
    Add(SourceAddArgs),
}

#[derive(Debug, Clone, Args)]
#[command(group(clap::ArgGroup::new("source").required(true).args(["person", "team", "site"])))]
struct SourceAddArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(value_name = "SEARCH", help = SEARCH_HELP)]
    search: String,
    #[arg(
        long,
        value_name = "ADDRESS",
        help = "The person whose mailbox, or with --onedrive whose OneDrive, to add"
    )]
    person: Option<String>,
    #[arg(
        long,
        conflicts_with = "onedrive",
        help = "The team whose group mailbox to add, by object id or mail address"
    )]
    team: Option<String>,
    #[arg(
        long,
        requires = "person",
        help = "Add the person's OneDrive, looked up in the directory, instead of their mailbox"
    )]
    onedrive: bool,
    #[arg(long, value_name = "URL", help = "The SharePoint site to add")]
    site: Option<String>,
    #[command(flatten)]
    digest: DigestArgs,
}

#[derive(Debug, Clone, Args)]
struct OperationArgs {
    #[command(subcommand)]
    command: OperationCommand,
}

#[derive(Debug, Clone, Subcommand)]
enum OperationCommand {
    #[command(
        about = "List a case's operations",
        long_about = "\
List a case's operations. The list shows both item reports and exports as \
exportResult, so their ACTION reads exportResult?, and --action report or \
--action export needs --resolve, which reads each operation on its own (four \
at a time) for its true action, counts and files. An operation that cannot \
be read keeps its list record, marked \"(not read)\" in ACTION and with \
resolveError in JSON, is kept whatever --action says, and the command exits \
4 with the list; a sign-in that fails still ends it.",
        after_help = "\
Examples:
  purview operation list <case>
  purview operation list <case> --status running
  purview operation list <case> --resolve --action export --json"
    )]
    List(OperationList),
    #[command(
        about = "Show one operation, or wait for it to finish",
        long_about = "\
Show one operation: its status, counts, result and files. --json includes \
each file's downloadUrl. An operation that finished without succeeding \
exits 4.

--wait reads the operation until it finishes: every 10 seconds for the first \
2 minutes, then every 30 seconds up to 10 minutes, then every minute. \
--wait-timeout (default 2h) ends the wait with exit 5, and Ctrl-C ends it \
with exit 130; either way the service carries on running the operation.",
        after_help = "\
Examples:
  purview operation get <case> <op>
  purview operation get <case> <op> --wait --wait-timeout 30m --json"
    )]
    Get(OperationGet),
}

#[derive(Debug, Clone, Args)]
struct DownloadArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(value_name = "OP", help = "An operation id: 32 hexadecimal characters")]
    operation: String,
    #[arg(
        long,
        value_name = "DIR",
        help = "Write the files here instead of the data directory"
    )]
    out: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        help = "Download only the file with this exact name, as 'operation get' shows it"
    )]
    file: Option<String>,
    #[arg(
        long,
        help = "Replace files that exist, including verified downloads, instead of refusing"
    )]
    overwrite: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum ActionArg {
    Any,
    Estimate,
    Report,
    Export,
}

#[derive(Debug, Clone, Args)]
struct OperationList {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(
        long,
        value_enum,
        default_value = "any",
        help = "Keep operations of this action; report and export need --resolve"
    )]
    action: ActionArg,
    #[arg(
        long,
        value_name = "S",
        help = "Keep operations in this status: notStarted, running, succeeded, \
partiallySucceeded, failed or submissionFailed"
    )]
    status: Option<String>,
    #[arg(
        long,
        help = "Read each operation on its own for its true action, counts and files"
    )]
    resolve: bool,
}

#[derive(Debug, Clone, Args)]
struct OperationGet {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(value_name = "OP", help = "An operation id: 32 hexadecimal characters")]
    operation: String,
    #[arg(long, help = "Read the operation until it finishes")]
    wait: bool,
    #[arg(
        long,
        value_name = "DUR",
        requires = "wait",
        help = "How long --wait waits, such as 30m or 2h (default 2h, at most 24h)"
    )]
    wait_timeout: Option<String>,
    #[arg(
        long,
        value_name = "DUR",
        requires = "wait",
        help = "A fixed interval between reads, at least 5s (default: 10s, then 30s after 2 \
minutes, then 60s after 10)"
    )]
    poll_interval: Option<String>,
    #[arg(
        long,
        help = "Download the evidence file of an estimate, item report or export and check \
whether every location was searched"
    )]
    check: bool,
}

#[derive(Debug, Clone, Args)]
struct EstimateArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(value_name = "SEARCH", help = SEARCH_HELP)]
    search: String,
    #[arg(
        long,
        requires = "reason",
        help = "Run even though the guard finds the search's query not narrowed; needs --reason"
    )]
    allow_generic: bool,
    #[arg(
        long,
        value_name = "TEXT",
        requires = "allow_generic",
        help = "Why a query that is not narrowed is needed; shown in the plan"
    )]
    reason: Option<String>,
    #[command(flatten)]
    agreed: AgreedArgs,
    #[arg(
        long,
        help = "Run even though an estimate of the case is not yet finished and may be a duplicate"
    )]
    allow_concurrent: bool,
    #[arg(
        long,
        conflicts_with_all = ["allow_concurrent", "no_wait"],
        help = "Wait for the case's unfinished estimates to finish, then plan and ask as usual"
    )]
    after_running: bool,
    #[arg(
        long,
        help = "Submit the estimate and stop, printing the commands that carry on"
    )]
    no_wait: bool,
    #[arg(
        long,
        help = "Wait for the estimate, but do not download or read its report zip"
    )]
    no_download: bool,
    #[arg(
        long,
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Exit 4 when a location failed or the report zip could not be checked"
    )]
    strict: bool,
    #[arg(
        long,
        value_name = "DUR",
        conflicts_with = "no_wait",
        help = "How long to wait for the estimate, such as 30m or 2h (default 2h, at most 24h)"
    )]
    wait_timeout: Option<String>,
    #[arg(
        long,
        value_name = "DUR",
        conflicts_with = "no_wait",
        help = "A fixed interval between reads, at least 5s (default: 10s, then 30s after 2 \
minutes, then 60s after 10)"
    )]
    poll_interval: Option<String>,
    #[arg(
        long,
        value_name = "DIR",
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Write the report zip here instead of the data directory"
    )]
    out: Option<String>,
    #[command(flatten)]
    digest: DigestArgs,
}

#[derive(Debug, Clone, Args)]
#[command(group(clap::ArgGroup::new("overrides").multiple(true).args(["allow_generic", "allow_large"])))]
struct ReportArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(value_name = "SEARCH", help = SEARCH_HELP)]
    search: String,
    #[arg(
        long,
        value_name = "NAME",
        help = "The report's name in Purview (default: naming.export_name in config.json)"
    )]
    name: Option<String>,
    #[arg(
        long,
        help = "Include the messages around each Teams hit; this or --no-teams-context is required"
    )]
    teams_context: bool,
    #[arg(
        long,
        help = "Leave out the messages around each Teams hit; this or --teams-context is required"
    )]
    no_teams_context: bool,
    #[arg(
        long,
        requires = "reason",
        help = "Run even though the guard finds the search's query not narrowed; needs --reason"
    )]
    allow_generic: bool,
    #[arg(
        long,
        requires = "reason",
        help = "Run even though the latest estimate passes volume.max_export_size, or cannot be \
compared with it; needs --reason"
    )]
    allow_large: bool,
    #[arg(
        long,
        value_name = "TEXT",
        requires = "overrides",
        help = "Why the override is needed; shown in the plan and sent as the report's description"
    )]
    reason: Option<String>,
    #[arg(
        long,
        value_name = "SHA256",
        help = "Send only if the plan's digest is this one, from an earlier plan; otherwise exit 3 (a dry run warns)"
    )]
    expect_digest: Option<String>,
    #[command(flatten)]
    agreed: AgreedArgs,
    #[arg(
        long,
        help = "Run even though an item report or export of the case is not yet finished and may \
be a duplicate"
    )]
    allow_concurrent: bool,
    #[arg(
        long,
        conflicts_with_all = ["allow_concurrent", "no_wait"],
        help = "Wait for the case's unfinished item reports and exports to finish, then plan and \
ask as usual"
    )]
    after_running: bool,
    #[arg(
        long,
        help = "Submit the report and stop, printing the commands that carry on"
    )]
    no_wait: bool,
    #[arg(
        long,
        help = "Wait for the report, but do not download or read its zip"
    )]
    no_download: bool,
    #[arg(
        long,
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Exit 4 when a location failed or the report zip could not be checked"
    )]
    strict: bool,
    #[arg(
        long,
        value_name = "DUR",
        conflicts_with = "no_wait",
        help = "How long to wait for the report, such as 30m or 2h (default 2h, at most 24h)"
    )]
    wait_timeout: Option<String>,
    #[arg(
        long,
        value_name = "DUR",
        conflicts_with = "no_wait",
        help = "A fixed interval between reads, at least 5s (default: 10s, then 30s after 2 \
minutes, then 60s after 10)"
    )]
    poll_interval: Option<String>,
    #[arg(
        long,
        value_name = "DIR",
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Write the report zip here instead of the data directory"
    )]
    out: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Add the report's profile to the result, as parse profile gives it with its \
defaults; exit 4 when it cannot be made"
    )]
    profile: bool,
}

#[derive(Debug, Clone, Args)]
struct ExportArgs {
    #[command(subcommand)]
    command: ExportCommand,
}

#[derive(Debug, Clone, Subcommand)]
enum ExportCommand {
    #[command(
        about = "Export a search's items as .msg files, with their item report",
        long_about = "\
Run an export of a search: a copy of every item found, with its message \
body and attachments, as .msg files in one or more Items.*.zip parts \
(documents in their own format), and the item report in a Reports-…zip \
part. The search gets the same checks as for report: every tenant mailbox \
with no sources, or named sources equal to its intended list, a query that \
passes the guard (--allow-generic with --reason \
overrides a query that is not narrowed), and a latest estimate whose size, \
times volume.size_factor_teams_context (default 4) when Teams context is on \
and the query can match Teams items, \
is within volume.max_export_size in config.json (default 10GiB), else \
--allow-large with --reason. An export can hold more than the estimate counts, and its \
download is large. Choose Teams context for each run with exactly one of \
--teams-context and --no-teams-context, which is checked before sign-in; \
defaults.teams_context in config.json no longer decides. An item \
report or export of the case not yet finished may be a duplicate, and \
needs --allow-concurrent, or --after-running to wait for it.

After approval, the export is polled to its end, then its report part is \
downloaded into the data directory (or --out). Its items are counted, and \
the items parts are downloaded only if the report lists at most --max-items \
items, else volume.export_items_per_estimated_item (10) times the latest \
estimate's count, and they total at most --max-size when given; otherwise \
the command exits 4 with ItemsNotDownloaded and names the 'download' \
command that fetches them. The limit counts report rows, one per file to \
download; the unique items, keyed as 'parse items' keys them and without \
Copilot conversations, are shown beside them in result.items. With Teams \
context on, exports held about 4 and 52 times the estimated count. Once \
every items part is downloaded, result.size gives their total and its \
ratio to the estimate's size. The report part's Locations file gives \
collection: complete when every location was searched, incomplete when one \
failed, and unchecked when the report was not read. Item content is never \
printed. --format pst asks for mail as .pst files in PSTs.* parts instead, \
which export index, export read and export attachment read; until a \
PST export made by this tool has been observed, only its report part is \
downloaded, the command exits 4 with ItemsNotDownloaded when there are other \
parts, and --max-items and --max-size are refused with it. \
--include-partially-indexed adds the search's partially indexed items \
(exportCriteria searchHits,partiallyIndexed), and the size compared then \
adds the estimate's unindexedItemsSize; an estimate without it cannot be \
compared. The default item limit counts indexed items only, so it may be \
low then; --max-items replaces it. --advanced-indexing, valid only with \
--include-partially-indexed, adds advancedIndexing to additionalOptions. \
What partially indexed items add to the report's rows is not yet checked. \
--html-transcripts, --cloud-attachments, --folder-paths, --condense-paths, \
--friendly-names and --split-by-location each add a value to \
additionalOptions; an export with any of them downloads its report part only, \
as with --format pst, and refuses --max-items and --max-size. \
--strict makes incomplete or unchecked exit 4. A stopped export resumes with 'operation get --wait \
--check', which fetches only the report part and prints its counts; \
'download' then fetches the items with no limit. The command waits by \
default, so it takes no --wait; --no-wait submits and stops. This command changes Purview: it shows a plan and sends it only \
when approved, by --yes or by answering y at a terminal.",
        after_help = "\
Examples:
  purview export create <case> <search> --teams-context --dry-run
  purview export create <case> <search> --teams-context --yes --strict
  purview export create <case> <search> --teams-context --yes --no-wait --json"
    )]
    Create(ExportCreateArgs),
    #[command(
        about = "Read the messages in an export's items zips on this computer, as JSON Lines",
        long_about = "\
Read each .msg in one or more Items.*.zip parts, and each item of the .pst \
files in PSTs.*.zip parts, that 'purview download' or 'export create' wrote, \
with no sign-in: from and sender, recipients, subject, dates, \
class, attachment names and sizes, and the body. The body is the HTML body \
converted to text when there is one, else the plain-text body, else the RTF one. An item with \
no body text gets error rtfOnly (only a compressed RTF body, which could not be decoded), \
attachmentOnly (its content is in its attachments, which 'export attachment' \
writes out), emptyBody or noBody, and the summary lists each item with an \
error by its place in its part, and by entry unless that is a readable name: it was not read, and may be what the search matched, since \
Purview's index reads text in images and attached files. A message attached \
to an item, to eight levels, is its attachment's message, with its own body, \
people, attachments and error; an error there counts the item too. Each zip is read in \
memory through limits on entries and sizes, and nothing is extracted.

A body keeps a link's text but not where it points, and every web address in \
it keeps only its scheme, host and path, because a query can hold a sign-in \
code. When a link itself is the evidence, open the .msg or .pst that the \
record's entry names in the zip.

Writes one JSON record per item (JSON Lines), or one document with --json, \
and a summary to stderr. Bodies are colleagues' and outside senders' mail, \
so the command refuses to write to a terminal: redirect standard output to \
a file in the data directory.

A .pst file is read in place. The record of an item in one gives the file as \
entry, its item (8 hex digits), its folder and, with --report, keyCopies, the \
number of items in the file with its Internet message ID; these three are null in \
every other record. When keyCopies is more than one, immutableId and \
locationId are null, since which copy each is cannot be told.

With --report, each item is joined to its row in the export's report, which \
adds the row's date, workload, conversation name, ids and status, and the \
filters of 'parse items' choose items by their rows, and messages of a Teams \
transcript by their own date and author. Without --report those \
fields (date, workload, conversationName, immutableId, locationId and \
exportStatus) are null in every record; sent and received are the message's \
own times, read from the .msg. --entry and \
--immutable-id read only the items named, and --item, with the one --entry \
that names a .pst file, only those items of it. --cut-quoted cuts each text body \
at the first line that starts quoted reply history, --dedup writes a message \
once however many mailboxes hold it, naming them in heldIn, and --thread-dedup drops \
an item that repeats an earlier one: the same Internet message ID, or for an \
item without one, the same conversation, date and sender. Each message it \
keeps without an error, its own or an attached message's, has copies, the number of records it stands for; to count them the \
items are read twice, so the run takes about twice as long. Without either \
flag, the summary on stderr says how many records --thread-dedup would drop.

A document from OneDrive or SharePoint (any file below SharePoint/) is not \
read: its record gives the zip's size and, with \
--report, its row's fields and document, as export index does. 'export \
document' writes one out. An HTML file of Teams messages gives one record \
for each, with kind transcript, its position, reactions and fileLinks. An entry of any other kind is listed the same way, \
with kind notUnderstood, since nothing here reads it. With --report, each \
item that the report says Purview did not export gets a record too, after \
the rest, with kind notExported, no entry, and the reason in exportError.

Exits 4 when an item has an error, an entry is not understood, an item was \
not exported, an entry has no report row, a row has no entry or is in a \
part not given, an --entry, --item or --immutable-id matched no item, or a \
.pst file could not be read in full; the summary \
on stderr, and the document's outcome under --json, say which. With filters, \
only the rows that pass them count. Exit 0 without --report does not show \
that the export is complete.",
        after_help = "\
Examples:
  purview export read <items.zip> > items.jsonl
  purview export read <items.zip> --report <Reports-…zip> --cut-quoted --thread-dedup > items.jsonl
  purview export read <items.zip> --report <Reports-…zip> --since 2026-03-01 --sender alex@contoso.example > items.jsonl
  purview export read <items.zip> --json --wrap-untrusted > items.json"
    )]
    Read(Box<ExportReadArgs>),
    #[command(
        about = "List the items in an export's items zips and join them to its report, as JSON Lines",
        long_about = "\
List each item in one or more Items.*.zip and PSTs.*.zip parts that \
'purview download' or 'export create' wrote, with no sign-in and no message \
but Teams transcripts read: its entry name (Exchange/Items/<32 hex digits>.msg, or its \
folder path and a readable name), its \
part, its kind (message, document, transcript for an HTML file of Teams messages, or notUnderstood for what nothing here reads), and its compressed and uncompressed \
size. Documents from OneDrive and \
SharePoint (any file below SharePoint/) are listed too, \
and their records add document: the file name, extension, original path, \
link, authors, created and modified times and SHA-256 that the report row \
gives. Empty folders are counted and not listed. Each item of a .pst file \
is listed from its folders: entry is the .pst file, item the item's place in \
it (8 hex digits), folder its folder path, and itemClass, itemSize and \
itemDelivered what the folder says of it; these are null for every other \
record. A part's name is the name the \
service gave the file, from the manifest.json beside it, else its file \
name.

With --report, the export's Reports-…zip part, or an Items_N_*.csv file \
from it, each entry is joined to its report row through the row's Target \
path, an item of a .pst file by its Internet message ID among the rows of \
that file, and the record gains the row's key, keyKind, class, date, sender, \
senderDomain, recipientCount, title, conversationType, workload, \
hasAttachment, immutableId, internetMessageId, locationId, exportStatus \
(the row's Status) and exportError (its Error detail); joined is true or \
false. Each item that the report says Purview did not export gets a record \
after the rest, with kind notExported and no entry. keyCopies says how many \
items of the .pst file have the ID; when more than one does, immutableId and \
locationId are null, since which copy each is cannot be told. Without \
--report, joined is null and those fields are null.

Writes one JSON record per entry or .pst item (JSON Lines), or one document \
with --json, and a summary to stderr. Exits 4 when an entry is not understood and, with \
--report, when an item was not exported, an entry has no row, a row has no \
entry, or a row names a part that was not given; and when a .pst file or a \
folder in it cannot be read.",
        after_help = "\
Examples:
  purview export index <items.zip> > index.jsonl
  purview export index <items.zip>... --report <Reports-…zip> > index.jsonl
  purview --json export index <items.zip> --report <Items_0_….csv>"
    )]
    Index(ExportIndexArgs),
    #[command(
        about = "Write one attachment of one item in an export's items zip into a directory",
        long_about = "\
Write one attachment of one item in an export, a .msg in an Items.*.zip part \
or an item of a .pst file in a PSTs.*.zip part, into the \
directory --out names, with no sign-in, so that an item export read could \
not read (error attachmentOnly, say) can be looked at. Purview's search \
matches text inside images and attached files, so such an item may be a \
hit. --entry is the record's entry, --item its item when the entry is a .pst \
file, and --index the attachment's place in \
its attachments list (needed when there is more than one). --index 2.1 is \
attachment 1 of the message attached at 2. An attached message is not itself \
a file to write: export read gives its text.

Every kind of attachment is written, as the item holds it: images, PDFs, \
Office files, archives and programs alike. The file is named from the entry, \
or for a .pst item from the numbers of its part, file and item, \
and the index, never from the attachment's own name. Its extension is that \
of an image (PNG, JPEG, GIF, BMP, WebP, TIFF), a PDF or UTF-8 text when its \
bytes show one (script source is written as .txt), \
else the last extension of the attachment's name when it is 1 to 16 \
letters and digits, else none; the result and a warning say which. \
Shortcuts, themes and search or library descriptions (.lnk, .pif, .url, \
.website, .scf, .desktop, .webloc, .inetloc, .library-ms, \
.searchConnector-ms, .search-ms, .theme, .themepack, .deskthemepack, in any \
case, after trailing dots and white space are removed) are written with no \
extension and a warning, because a file browser acts on them merely by \
showing them; a kind recognised from the bytes keeps its extension, so a \
text .url is written as .txt. --entry is matched exactly as given. It \
never replaces an existing file. On Unix it is created with mode 0600; on \
Windows it takes the permissions of --out, so choose a private directory. \
The file is marked as downloaded from the internet: a Zone.Identifier \
stream with ZoneId=3 on Windows, the com.apple.quarantine attribute on \
macOS, nothing on Linux; a marker that cannot be set is a warning, and the \
file is kept. Nothing of the attachment is printed. No attachment is safe \
to open as such: it can carry macros, scripts or a program, and some kinds \
(shortcuts, themes and search or library descriptions, as above) act when \
a file browser merely shows them. Look at the file raw first ('file', \
'xxd | head', 'strings'), and open it only in a viewer you trust with \
macros and scripts off; activeKind flags such a kind, by the extension \
written, the attachment's own or its declared type, and for a PDF the result's \
activeContent names the markers found.",
        after_help = "\
Examples:
  purview export attachment <Items.1.001.zip> --entry Exchange/Items/<id>.msg --out <dir>
  purview export attachment <PSTs.001.zip> --entry <file.pst> --item 00200024 --out <dir>
  purview --json export attachment <items.zip> --entry <entry> --index 2.1 --out <dir>"
    )]
    Attachment(ExportAttachmentArgs),
    #[command(
        about = "Write one document of an export's items zip into a directory",
        long_about = "\
Write one document, a file from OneDrive or SharePoint that export index \
and export read list by their report rows alone, out of an export's \
Items.*.zip part into the directory --out names, with no sign-in. --entry is \
the record's entry, a file below SharePoint/; any other entry is refused before the zip is opened, and a \
part of a PST export that does not hold it with PstPart.

The document's bytes are written as the export holds them, in a file named \
from the entry (<32 hex digits>.<extension>, or document-<32 hex \
digits>.<extension> when the entry has a readable name, without the \
extension when it is not 1 to 16 letters and digits, or is a shortcut's, a theme's \
or a search or library description's: .lnk, .pif, .url, .website, .scf, \
.desktop, .webloc, .inetloc, .library-ms, .searchConnector-ms, .search-ms, \
.theme, .themepack or .deskthemepack, in any case, after trailing dots and \
white space are removed, which a file browser acts on merely by showing \
them and which also get a warning), never from the document's own name, \
and never replaces an existing file. --entry is matched exactly as given. \
On Unix it is created with mode 0600; on Windows it takes the permissions \
of --out, so choose a private directory. The file is marked as downloaded from the internet: a \
Zone.Identifier stream with ZoneId=3 on Windows, the com.apple.quarantine \
attribute on macOS, nothing on Linux; a marker that cannot be set is a \
warning, and the file is kept. \
Nothing of the document is printed; the result gives its size and SHA-256. \
A document is not safe to open as such: it can carry macros, scripts or a \
program, and some kinds (shortcuts, themes and search or library \
descriptions, as above) act when a file browser merely shows them. Look at \
the file raw first ('file', 'xxd | head', 'strings'), and open it only in a viewer you trust \
with macros and scripts off; activeKind flags such a kind, and for a PDF \
the result's activeContent names the markers found.",
        after_help = "\
Examples:
  purview export document <Items.1.001.zip> --entry SharePoint/Items/<id>.docx --out <dir>
  purview --json export document <items.zip> --entry <entry> --out <dir> --max-entry-bytes 512MiB"
    )]
    Document(ExportDocumentArgs),
}

#[derive(Debug, Clone, Args)]
struct ExportDocumentArgs {
    #[arg(value_name = "ITEMS_ZIP", help = "An export's Items.*.zip part")]
    zip: PathBuf,
    #[arg(
        long,
        value_name = "ENTRY",
        help = "The document's entry, as export index gives it, such as \
SharePoint/Items/<id>.docx"
    )]
    entry: String,
    #[arg(
        long,
        value_name = "SIZE",
        help = "Largest document to read, such as 64MiB (default); the document is held in \
memory"
    )]
    max_entry_bytes: Option<String>,
    #[arg(
        long,
        value_name = "DIR",
        help = "An existing directory to write the document into, such as the export's own \
directory in the data directory"
    )]
    out: PathBuf,
}

#[derive(Debug, Clone, Args)]
struct ExportAttachmentArgs {
    #[arg(
        value_name = "ITEMS_ZIP",
        help = "An export's Items.*.zip or PSTs.*.zip part"
    )]
    zip: PathBuf,
    #[arg(
        long,
        value_name = "ENTRY",
        help = "The item's entry, as export read gives it, such as Exchange/Items/<id>.msg or a \
.pst file"
    )]
    entry: String,
    #[arg(
        long,
        value_name = "ITEM",
        help = "The item in the .pst file that --entry names, by its record's item (8 hex digits)"
    )]
    item: Option<String>,
    #[arg(
        long,
        value_name = "N",
        allow_negative_numbers = true,
        help = "The attachment's place in the record's attachments, from 0; needed when the \
item has more than one. 2.1 is attachment 1 of the message attached at 2"
    )]
    index: Option<String>,
    #[arg(
        long,
        value_name = "SIZE",
        help = "Largest .msg, or most of a .pst item, to read, such as 64MiB (default), as for \
export read"
    )]
    max_entry_bytes: Option<String>,
    #[arg(
        long,
        value_name = "DIR",
        help = "An existing directory to write the attachment into, such as the export's own \
directory in the data directory"
    )]
    out: PathBuf,
}

#[derive(Debug, Clone, Args)]
struct ExportIndexArgs {
    #[arg(
        value_name = "ITEMS_ZIP",
        required = true,
        help = "An export's Items.*.zip or PSTs.*.zip part"
    )]
    zips: Vec<PathBuf>,
    #[arg(
        long,
        value_name = "REPORT",
        help = "The export's Reports-…zip part, or an Items_N_*.csv file from it, to join to; once for each export given"
    )]
    report: Vec<PathBuf>,
    #[arg(
        long,
        help = "Write JSON Lines, the default; refused with --json or PURVIEW_JSON"
    )]
    jsonl: bool,
    #[arg(
        long,
        help = "With --json, write a document of more than 10000 records, all held in memory"
    )]
    force_buffer: bool,
    #[arg(
        long,
        help = "Also list Microsoft 365 Copilot conversations (Item class \
                IPM.SkypeTeams.Message.Copilot.*, known from --report), which are counted and \
                not listed by default"
    )]
    include_copilot: bool,
}

#[derive(Debug, Clone, Args)]
struct ExportReadArgs {
    #[arg(
        value_name = "ITEMS_ZIP",
        required = true,
        help = "An export's Items.*.zip or PSTs.*.zip part"
    )]
    zips: Vec<PathBuf>,
    #[arg(
        long,
        value_name = "SIZE",
        help = "Largest .msg or PST item to read, such as 64MiB (default); a larger one gets error entryTooLarge"
    )]
    max_entry_bytes: Option<String>,
    #[arg(
        long,
        value_name = "N",
        help = "Longest body, in characters (default 200000); a longer one is cut and bodyTruncated set"
    )]
    max_body_chars: Option<usize>,
    #[arg(
        long,
        value_name = "N",
        allow_negative_numbers = true,
        help = "Threads that parse items, 1 to 16 (default 4); the output is the same for every value"
    )]
    jobs: Option<String>,
    #[arg(
        long,
        value_name = "REPORT",
        help = "The export's Reports-…zip part, or an Items_N_*.csv file from it, to join each item to its row; once for each export given"
    )]
    report: Vec<PathBuf>,
    #[command(flatten)]
    filters: ItemFilterArgs,
    #[arg(
        long,
        value_name = "BODY",
        value_enum,
        default_value_t = BodyArg::Text,
        help = "The body: text (HTML converted, else plain text, else the RTF body), html (the HTML as sent, else as text; its URL redaction has known gaps, see docs/SPEC.md) or none"
    )]
    body: BodyArg,
    #[arg(long, help = "Add the transport headers, when the item has them")]
    headers: bool,
    #[arg(
        long,
        help = "Cut each text body at the first line that starts quoted reply history"
    )]
    cut_quoted: bool,
    #[arg(
        long,
        help = "Drop an item with an earlier item's Internet message ID, or, without one, its conversation, date and sender"
    )]
    thread_dedup: bool,
    #[arg(
        long,
        conflicts_with = "thread_dedup",
        help = "Write a message once when several mailboxes or exports hold the same copy of it, attachments and all, and name each place in heldIn; reads the items twice"
    )]
    dedup: bool,
    #[arg(
        long = "entry",
        value_name = "NAME",
        help = "Read only this entry, such as Exchange/Items/<id>.msg, or every item of a .pst file; may be repeated"
    )]
    entries: Vec<String>,
    #[arg(
        long = "item",
        value_name = "ITEM",
        help = "Of the one .pst file that --entry names, read only this item, by its record's item (8 hex digits); may be repeated"
    )]
    items: Vec<String>,
    #[arg(
        long = "immutable-id",
        value_name = "ID",
        help = "Read only the item whose report row has this Immutable ID; may be repeated; needs --report"
    )]
    immutable_ids: Vec<String>,
    #[arg(
        long = "match",
        value_name = "TERM",
        help = "Mark each record's localMatch: whether its own text, or that of a message attached to it, holds this word, phrase or prefix (word*); may be repeated"
    )]
    matches: Vec<String>,
    #[arg(
        long,
        value_name = "KQL",
        help = "Mark each record's localMatch by the words and phrases of this query, such as the search's contentQuery"
    )]
    match_query: Option<String>,
    #[arg(
        long = "match-weak",
        value_name = "TERM",
        help = "With --match or --match-query, a weaker form such as a forename: a record it alone finds counts as weakOnly, never addressOnly; may be repeated"
    )]
    match_weak: Vec<String>,
    #[arg(
        long = "near",
        value_name = "TERM",
        help = "With --within, set each record's nearMatched: whether its body holds a --match or --match-query term within N words of this word, phrase or prefix; may be repeated"
    )]
    near: Vec<String>,
    #[arg(
        long,
        value_name = "N",
        help = "With --near, the most words, 1 to 50, that may stand between a term and a --near term"
    )]
    within: Option<String>,
    #[arg(
        long,
        help = "Write JSON Lines, the default; refused with --json or PURVIEW_JSON"
    )]
    jsonl: bool,
    #[arg(
        long,
        help = "With --json, write a document of more than 10000 records, all held in memory"
    )]
    force_buffer: bool,
}

/// `export read --body`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum BodyArg {
    Text,
    Html,
    None,
}

#[derive(Debug, Clone, Args)]
#[command(group(clap::ArgGroup::new("overrides").multiple(true).args(["allow_generic", "allow_large"])))]
struct ExportCreateArgs {
    #[arg(value_name = "CASE", help = CASE_HELP)]
    case: String,
    #[arg(value_name = "SEARCH", help = SEARCH_HELP)]
    search: String,
    #[arg(
        long,
        value_name = "NAME",
        help = "The export's name in Purview (default: naming.export_name in config.json)"
    )]
    name: Option<String>,
    #[arg(
        long,
        help = "Include the messages around each Teams hit; this or --no-teams-context is required"
    )]
    teams_context: bool,
    #[arg(
        long,
        help = "Leave out the messages around each Teams hit; this or --teams-context is required"
    )]
    no_teams_context: bool,
    #[arg(
        long,
        requires = "reason",
        help = "Run even though the guard finds the search's query not narrowed; needs --reason"
    )]
    allow_generic: bool,
    #[arg(
        long,
        requires = "reason",
        help = "Run even though the latest estimate passes volume.max_export_size, or cannot be \
compared with it; needs --reason"
    )]
    allow_large: bool,
    #[arg(
        long,
        value_name = "TEXT",
        requires = "overrides",
        help = "Why the override is needed; shown in the plan and sent as the export's description"
    )]
    reason: Option<String>,
    #[arg(
        long,
        value_name = "SHA256",
        help = "Send only if the plan's digest is this one, from an earlier plan; otherwise exit 3 (a dry run warns)"
    )]
    expect_digest: Option<String>,
    #[command(flatten)]
    agreed: AgreedArgs,
    #[arg(
        long,
        help = "Run even though an item report or export of the case is not yet finished and may \
be a duplicate"
    )]
    allow_concurrent: bool,
    #[arg(
        long,
        conflicts_with_all = ["allow_concurrent", "no_wait"],
        help = "Wait for the case's unfinished item reports and exports to finish, then plan and \
ask as usual"
    )]
    after_running: bool,
    #[arg(
        long,
        help = "Submit the export and stop, printing the command that carries on"
    )]
    no_wait: bool,
    #[arg(long, help = "Wait for the export, but download none of its files")]
    no_download: bool,
    #[arg(
        long,
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Exit 4 when a location failed or the export's report could not be checked"
    )]
    strict: bool,
    #[arg(
        long,
        value_name = "DUR",
        conflicts_with = "no_wait",
        help = "How long to wait for the export, such as 30m or 2h (default 2h, at most 24h)"
    )]
    wait_timeout: Option<String>,
    #[arg(
        long,
        value_name = "DUR",
        conflicts_with = "no_wait",
        help = "A fixed interval between reads, at least 5s (default: 10s, then 30s after 2 \
minutes, then 60s after 10)"
    )]
    poll_interval: Option<String>,
    #[arg(
        long,
        value_name = "DIR",
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Write the export's files here instead of the data directory"
    )]
    out: Option<String>,
    #[arg(
        long,
        value_name = "N",
        value_parser = positive_count,
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Download the items parts only if the export's report lists at most N items \
(default: volume.export_items_per_estimated_item, 10, times the latest estimate's count)"
    )]
    max_items: Option<u64>,
    #[arg(
        long,
        value_name = "SIZE",
        value_parser = size_value,
        conflicts_with_all = ["no_download", "no_wait"],
        help = "Download the items parts only if together they are at most SIZE, such as 2GiB"
    )]
    max_size: Option<u64>,
    #[arg(
        long,
        value_enum,
        value_name = "FORMAT",
        default_value_t = FormatArg::Msg,
        help = "msg (the default) for .msg files, or pst for .pst files \
in PSTs.* parts, of which only the report part is downloaded"
    )]
    format: FormatArg,
    #[arg(
        long,
        help = "Export the search's partially indexed items too (exportCriteria \
searchHits,partiallyIndexed); the size compared includes them"
    )]
    include_partially_indexed: bool,
    #[arg(
        long,
        requires = "include_partially_indexed",
        help = "Ask for advanced indexing of the partially indexed items (additionalOptions \
advancedIndexing); needs --include-partially-indexed"
    )]
    advanced_indexing: bool,
    #[arg(
        long,
        help = "Ask for Teams conversations as HTML transcripts (additionalOptions \
htmlTranscripts); as each of the five options after it, only the report part is then downloaded"
    )]
    html_transcripts: bool,
    #[arg(
        long,
        help = "Ask for the files that messages link to (cloudAttachments); the estimate does not count \
them"
    )]
    cloud_attachments: bool,
    #[arg(
        long,
        help = "Ask for each item's folder path in the export (includeFolderAndPath)"
    )]
    folder_paths: bool,
    #[arg(long, help = "Ask for long paths to be shortened (condensePaths)")]
    condense_paths: bool,
    #[arg(
        long,
        help = "Ask for file names made from subjects and file names (friendlyName)"
    )]
    friendly_names: bool,
    #[arg(
        long,
        help = "Ask for the export to be split by location (splitSource)"
    )]
    split_by_location: bool,
}

impl ExportCreateArgs {
    fn extras(&self) -> crate::model::requests::ExportExtras {
        crate::model::requests::ExportExtras {
            html_transcripts: self.html_transcripts,
            cloud_attachments: self.cloud_attachments,
            folder_paths: self.folder_paths,
            condense_paths: self.condense_paths,
            friendly_names: self.friendly_names,
            split_by_location: self.split_by_location,
        }
    }
}

/// `export create --format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum FormatArg {
    Msg,
    Pst,
}

impl From<FormatArg> for crate::model::requests::ExportFormat {
    fn from(format: FormatArg) -> Self {
        match format {
            FormatArg::Msg => Self::Msg,
            FormatArg::Pst => Self::Pst,
        }
    }
}

#[derive(Debug, Clone, Args)]
struct AuthLogin {
    #[arg(
        long,
        value_name = "GUID",
        help = "Application (client) id of the app registration [env: PURVIEW_CLIENT_ID]"
    )]
    client_id: Option<String>,
    #[arg(
        long,
        value_name = "GUID",
        help = "Directory (tenant) id [env: PURVIEW_TENANT_ID]"
    )]
    tenant_id: Option<String>,
    #[arg(
        long,
        help = "Ask for eDiscovery.Read.All instead of eDiscovery.ReadWrite.All; every write is \
then refused"
    )]
    read_only: bool,
    #[arg(
        long,
        help = "Sign in in the system browser on this computer instead of with a device code"
    )]
    browser: bool,
}

/// Defaults for flags, from the `PURVIEW_*` variables in `Env::vars`. The
/// boolean ones accept `true` or `false`, and an empty or unset variable
/// is `false`. The text ones are taken as given; an empty one is unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FlagDefaults {
    json: bool,
    results_only: bool,
    plain: bool,
    no_input: bool,
    verbose: bool,
    wrap_untrusted: bool,
    yes: bool,
    no_write: bool,
    select: Option<String>,
    account: Option<String>,
    timeout: Option<String>,
    trace_dir: Option<String>,
    client_id: Option<String>,
    tenant_id: Option<String>,
}

impl FlagDefaults {
    fn from_vars(vars: &BTreeMap<String, OsString>) -> std::result::Result<Self, String> {
        let flag = |name: &str| match vars.get(name) {
            None => Ok(false),
            Some(value) if value.is_empty() || value == "false" => Ok(false),
            Some(value) if value == "true" => Ok(true),
            Some(_) => Err(format!("{name} must be true or false")),
        };
        let text = |name: &str| match vars.get(name) {
            None => Ok(None),
            Some(value) => match value.to_str() {
                Some(text) if text.trim().is_empty() => Ok(None),
                Some(text) => Ok(Some(text.trim().to_owned())),
                None => Err(format!("{name} is not valid UTF-8")),
            },
        };
        Ok(Self {
            json: flag("PURVIEW_JSON")?,
            results_only: flag("PURVIEW_RESULTS_ONLY")?,
            plain: flag("PURVIEW_PLAIN")?,
            no_input: flag("PURVIEW_NO_INPUT")?,
            verbose: flag("PURVIEW_VERBOSE")?,
            wrap_untrusted: flag("PURVIEW_WRAP_UNTRUSTED")?,
            yes: flag("PURVIEW_YES")?,
            no_write: flag("PURVIEW_NO_WRITE")?,
            select: text("PURVIEW_SELECT")?,
            account: text("PURVIEW_ACCOUNT")?,
            timeout: text("PURVIEW_TIMEOUT")?,
            trace_dir: text("PURVIEW_TRACE_DIR")?,
            client_id: text("PURVIEW_CLIENT_ID")?,
            tenant_id: text("PURVIEW_TENANT_ID")?,
        })
    }
}

/// The global settings a command reads, after flags and their variables
/// are combined.
#[derive(Debug, Clone, Default)]
struct Globals {
    account: Option<String>,
    no_input: bool,
    /// `--yes`: approve a write.
    yes: bool,
    /// `--dry-run`: plan a write and send nothing. Wins over `--yes`.
    dry_run: bool,
    /// `--no-write`: refuse every write command before sign-in.
    no_write: bool,
    verbose: bool,
    /// The per-request Graph timeout, already resolved (`0` is 60 s).
    timeout: Duration,
    trace_dir: Option<PathBuf>,
    client_id: Option<String>,
    tenant_id: Option<String>,
}

impl Globals {
    /// An explicit flag wins over its variable. An explicit flag that is
    /// blank is an error, never a fall back to the variable or the
    /// default: `--account "$unset"` must not act on the default account.
    fn new(cli: &GlobalArgs, defaults: &FlagDefaults) -> Result<Self> {
        Ok(Self {
            account: match cli.account.as_deref() {
                Some(value) => Some(explicit("--account", value)?),
                None => defaults.account.clone(),
            },
            no_input: cli.no_input || defaults.no_input,
            yes: cli.yes || defaults.yes,
            dry_run: cli.dry_run,
            no_write: cli.no_write || defaults.no_write,
            verbose: cli.verbose || defaults.verbose,
            timeout: match cli.timeout.as_deref() {
                Some(value) => graph_timeout("--timeout", &explicit("--timeout", value)?)?,
                None => match defaults.timeout.as_deref() {
                    Some(value) => graph_timeout("PURVIEW_TIMEOUT", value)?,
                    None => DEFAULT_TIMEOUT,
                },
            },
            trace_dir: match cli.trace.as_deref() {
                Some(dir) => Some(PathBuf::from(explicit(
                    "--trace",
                    dir.to_str().ok_or_else(|| {
                        PurviewError::message("--trace was given a path that is not UTF-8")
                    })?,
                )?)),
                None => defaults.trace_dir.as_deref().map(PathBuf::from),
            },
            client_id: defaults.client_id.clone(),
            tenant_id: defaults.tenant_id.clone(),
        })
    }
}

/// A per-request Graph timeout in whole seconds: `0` means the default of
/// 60, and at most `MAX_TIMEOUT_SECONDS`.
fn graph_timeout(name: &str, value: &str) -> Result<Duration> {
    match value.trim().parse::<u64>() {
        Ok(0) => Ok(DEFAULT_TIMEOUT),
        Ok(seconds) if seconds <= MAX_TIMEOUT_SECONDS => Ok(Duration::from_secs(seconds)),
        _ => Err(PurviewError::message(format!(
            "{name} must be a whole number of seconds from 0 to {MAX_TIMEOUT_SECONDS}"
        ))),
    }
}

/// The trimmed value of a flag given on the command line, refused when
/// blank.
fn explicit(flag: &str, value: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(PurviewError::message(format!(
            "{flag} was given an empty value; pass a value or leave the flag out"
        )));
    }
    Ok(value.to_owned())
}

/// `word` when it is exactly `--` and the long name of a flag of some
/// command in the tree, compared with the tree's own names.
fn known_long_flag(word: &str) -> Option<String> {
    fn walk(command: &clap::Command, word: &str) -> Option<String> {
        command
            .get_arguments()
            .filter_map(clap::Arg::get_long)
            .map(|long| format!("--{long}"))
            .find(|flag| flag == word)
            .or_else(|| {
                command
                    .get_subcommands()
                    .find_map(|subcommand| walk(subcommand, word))
            })
    }
    // Building adds Clap's own `--help` and `--version`.
    let mut tree = command();
    tree.build();
    walk(&tree, word)
}

/// The whole Clap tree, for the test that keeps `docs/purview.1` in step
/// with the flags the binary accepts.
#[doc(hidden)]
pub fn command() -> clap::Command {
    Cli::command()
}

/// What a command produced. Exit code 0 is success; a fatal error is an
/// `Err` from the command, which the top-level printer turns into exit 1.
/// `stdout_value` is the JSON document written to stdout, after redaction,
/// when one was written in full.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub exit_code: i32,
    pub stdout_value: Option<Value>,
}

impl Outcome {
    fn success(stdout_value: Option<Value>) -> Self {
        Self {
            exit_code: 0,
            stdout_value,
        }
    }

    fn failure(stdout_value: Option<Value>) -> Self {
        Self {
            exit_code: 1,
            stdout_value,
        }
    }
}

/// Runs the process's own command line and returns its exit code.
pub async fn execute() -> i32 {
    execute_with(Env::production(), std::env::args_os())
        .await
        .exit_code
}

/// Runs one command line in-process against `env`. Everything the command
/// prints goes to `env.stdout` and `env.stderr`, through the redactor; JSON
/// is redacted as a value before it is serialised. A failure to write or
/// flush stdout makes the exit code 1.
#[doc(hidden)]
pub async fn execute_with<I, T>(env: Env, args: I) -> Outcome
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    drive(
        env,
        &args,
        Cli::try_parse_from(&args).map(|cli| (cli.globals, cli.command)),
        async |env: &mut Env, options: &OutputOptions, globals: &Globals, command: Command| {
            run(env, options, globals, command).await
        },
    )
    .await
}

/// The options a write takes, and nothing else: the command line of
/// `execute_write_with`.
#[derive(Debug, Clone, Parser)]
#[command(name = "purview", bin_name = "purview")]
struct WriteCli {
    #[command(flatten)]
    globals: GlobalArgs,
}

/// Runs `command` through the write runner, with the global options in
/// `args`, as a write subcommand would run. For tests of the safety
/// framework (`docs/SPEC.md` section 8.4), which needs a write command that
/// no release has.
#[doc(hidden)]
pub async fn execute_write_with<I, T>(env: Env, args: I, command: Box<dyn WriteCommand>) -> Outcome
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    drive(
        env,
        &args,
        WriteCli::try_parse_from(&args).map(|cli| (cli.globals, command)),
        async |env: &mut Env,
               options: &OutputOptions,
               globals: &Globals,
               mut command: Box<dyn WriteCommand>| {
            write_command(env, options, globals, command.as_mut()).await
        },
    )
    .await
}

/// Parses, runs and prints one command line: the flag defaults from
/// `Env::vars`, the output options and globals, the command, then the
/// document or error, and the checks that both streams were written.
async fn drive<P>(
    mut env: Env,
    args: &[OsString],
    parsed: std::result::Result<(GlobalArgs, P), clap::Error>,
    command: impl AsyncFnOnce(&mut Env, &OutputOptions, &Globals, P) -> Result<Outcome>,
) -> Outcome {
    let defaults = FlagDefaults::from_vars(&env.vars);
    // Read on its own, so that an invalid PURVIEW_PLAIN or
    // PURVIEW_RESULTS_ONLY still gets its error in JSON when asked.
    let json_default = env
        .vars
        .get("PURVIEW_JSON")
        .is_some_and(|value| value == "true");
    let mut printer = Printer::default();
    let mut outcome = match (parsed, defaults) {
        (Ok((globals, payload)), Ok(defaults)) => {
            let json_mode = output_format(&globals, &defaults) == OutputFormat::Json;
            let result = match (
                output_options(&globals, &defaults),
                Globals::new(&globals, &defaults),
            ) {
                (Ok(options), Ok(globals)) => command(&mut env, &options, &globals, payload).await,
                (Err(error), _) | (_, Err(error)) => Err(error),
            };
            match result {
                Ok(outcome) => printer.deliver(&mut env, outcome),
                // A command that failed because stdout refused its output
                // gets the output diagnostic, not a second error.
                Err(PurviewError::Io(error)) if env.stdout.has_failed() => {
                    printer.output_failed(&mut env, &error)
                }
                Err(error) if env.stdout.has_failed() => printer.output_failed(&mut env, &error),
                Err(error) => printer.fail(&mut env, json_mode, &error),
            }
        }
        (Ok((globals, _)), Err(message)) => {
            let usage = Cli::command().render_usage().to_string();
            let message = format!(
                "{message}\n\n{}\n\nFor more information, try '--help'.",
                usage.trim_end()
            );
            printer.fail(
                &mut env,
                globals.json || (json_default && !globals.plain),
                &PurviewError::message(message),
            )
        }
        (Err(error), _) => printer.parse_failure(&mut env, args, json_default, error),
    };
    if let Err(error) = env.stdout.finish() {
        outcome = printer.output_failed(&mut env, &error);
    }
    // A run that opened a trace ends by saying what it wrote, whatever its
    // outcome: the files hold tenant data, and the operator removes them.
    // It is the last line on stderr; a run that could not say it fails.
    if let Some(trace) = env.trace.take() {
        if writeln!(env.stderr, "{}", trace.summary()).is_err() {
            outcome.exit_code = 1;
        }
    }
    if env.stderr.finish().is_err() {
        outcome.exit_code = 1;
    }
    outcome
}

/// The output format: a flag given on the command line wins over the
/// `PURVIEW_*` variable behind the other one, so `--plain` overrides
/// `PURVIEW_JSON=true` and `--json` overrides `PURVIEW_PLAIN=true`. With
/// both flags, or both variables and no flag, JSON wins.
fn output_format(cli: &GlobalArgs, defaults: &FlagDefaults) -> OutputFormat {
    if cli.json {
        OutputFormat::Json
    } else if cli.plain {
        OutputFormat::Plain
    } else if defaults.json {
        OutputFormat::Json
    } else if defaults.plain {
        OutputFormat::Plain
    } else {
        OutputFormat::Table
    }
}

fn output_options(cli: &GlobalArgs, defaults: &FlagDefaults) -> Result<OutputOptions> {
    let select = match cli.select.as_deref() {
        Some(value) => explicit("--select", value)?,
        None => defaults.select.clone().unwrap_or_default(),
    };
    Ok(OutputOptions {
        format: output_format(cli, defaults),
        select,
        results_only: cli.results_only || defaults.results_only,
        wrap_untrusted: cli.wrap_untrusted || defaults.wrap_untrusted,
    })
}

/// Writes results and errors, and remembers whether stdout has already
/// failed, so the failure is reported once and no second document follows
/// a partial one.
#[derive(Debug, Default)]
struct Printer {
    stdout_failed: bool,
}

impl Printer {
    fn deliver(&mut self, env: &mut Env, outcome: Outcome) -> Outcome {
        let Some(value) = outcome.stdout_value else {
            return outcome;
        };
        match json_document(env, &value) {
            Some((safe, bytes)) => match env.stdout.write_all(&bytes) {
                Ok(()) => Outcome {
                    exit_code: outcome.exit_code,
                    stdout_value: Some(safe),
                },
                Err(error) => self.output_failed(env, &error),
            },
            None => self.fail(
                env,
                true,
                &PurviewError::message(
                    "refusing to print the result: a part of it outside a JSON string, such as \
                     a number, matches a secret the tool holds",
                ),
            ),
        }
    }

    /// Exit 1: the error document on stdout under `--json`, otherwise
    /// `Error: …` on stderr. An error document that cannot be printed
    /// safely falls back to stderr.
    fn fail(&mut self, env: &mut Env, json_mode: bool, error: &PurviewError) -> Outcome {
        if json_mode && !self.stdout_failed {
            if let Some((value, bytes)) = json_document(env, &error_value(error)) {
                return match env.stdout.write_all(&bytes) {
                    Ok(()) => Outcome::failure(Some(value)),
                    Err(write_error) => self.output_failed(env, &write_error),
                };
            }
        }
        let _ = writeln!(
            env.stderr,
            "Error: {}",
            sanitize_multiline(&error.to_string())
        );
        Outcome::failure(None)
    }

    /// Stdout could not be written or flushed: say so on stderr, once.
    fn output_failed(&mut self, env: &mut Env, error: &dyn std::fmt::Display) -> Outcome {
        if !self.stdout_failed {
            self.stdout_failed = true;
            let _ = writeln!(
                env.stderr,
                "Error: could not write to standard output: {}",
                sanitize(&error.to_string())
            );
        }
        Outcome::failure(None)
    }

    /// Clap's help is success on stdout. Any other parse failure is an
    /// argument error, exit 1, in the JSON error shape when JSON was asked
    /// for, and otherwise as `Error: …` followed by Clap's usage.
    fn parse_failure(
        &mut self,
        env: &mut Env,
        args: &[OsString],
        json_default: bool,
        error: clap::Error,
    ) -> Outcome {
        let rendered = if error.kind() == ErrorKind::DisplayVersion {
            format!("{}\n", version_line())
        } else {
            error.render().to_string()
        };
        if matches!(
            error.kind(),
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
        ) {
            return match env.stdout.write_all(rendered.as_bytes()) {
                Ok(()) => Outcome::success(None),
                Err(write_error) => self.output_failed(env, &write_error),
            };
        }
        let message = if error.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
            format!("a command is required\n\n{}", rendered.trim_end())
        } else if matches!(
            error.kind(),
            ErrorKind::UnknownArgument | ErrorKind::InvalidSubcommand
        ) {
            // Clap names the word it did not expect, and repeats it in its
            // tip; the word could be part of a pasted value, such as the
            // second word of an unquoted query. Only Clap's usage context
            // is kept, which is built from the command, never the input.
            let usage = match error.get(clap::error::ContextKind::Usage) {
                Some(clap::error::ContextValue::StyledStr(usage)) => {
                    format!("\n\n{}", usage.to_string().trim_end())
                }
                _ => String::new(),
            };
            // `--wait` exactly, on a command
            // that waits by default. It is compared with a constant, so
            // nothing of the input is printed (#83).
            let wait = matches!(
                error.get(clap::error::ContextKind::InvalidArg),
                Some(clap::error::ContextValue::String(word)) if word == "--wait"
            ) && WAITS_BY_DEFAULT.iter().any(|command| {
                usage
                    .trim_start()
                    .strip_prefix("Usage: purview ")
                    .and_then(|rest| rest.strip_prefix(command))
                    .is_some_and(|rest| rest.starts_with(' '))
            });
            // A word equal to a long flag of some command in the tree is
            // the tool's own text, not the input's, so it may be named: an
            // agent that passed a flag to the wrong command learns which.
            // Clap gives `--flag` for `--flag=value`, and anything else is
            // withheld as before.
            let known = match error.get(clap::error::ContextKind::InvalidArg) {
                Some(clap::error::ContextValue::String(word)) => known_long_flag(word),
                _ => None,
            };
            if wait {
                format!(
                    "this command waits by default and takes no --wait; leave it out, or give \
                     --no-wait to submit and stop{usage}\n\nFor more information, try '--help'."
                )
            } else if let Some(flag) = known {
                format!(
                    "{flag} is not accepted here; it is a flag of this tool, so check which \
                     command takes it, and that it comes before any --{usage}\n\nFor more \
                     information, try '--help'."
                )
            } else {
                format!(
                    "an argument that this command does not take (not repeated here); quote a \
                     value that holds spaces{usage}\n\nFor more information, try '--help'."
                )
            }
        } else {
            let text = rendered.trim();
            text.strip_prefix("error: ").unwrap_or(text).to_owned()
        };
        // Clap quotes the value it refused, which could be a secret pasted
        // into the wrong place. That value is left out, and any other URL in
        // the message is redacted as in free text.
        let message = match error.get(clap::error::ContextKind::InvalidValue) {
            Some(clap::error::ContextValue::String(value)) if !value.is_empty() => {
                message.replace(&format!(" '{value}'"), "")
            }
            _ => message,
        };
        let message = crate::redact::urls_in_text(&message, &env.redactor);
        let json_mode = json_requested(args, json_default);
        self.fail(env, json_mode, &PurviewError::message(message))
    }
}

/// The document as it will be printed: strings redacted as values, then
/// serialised with a final newline. `None` when the serialised bytes still
/// match a secret, which can only happen outside string contents (a number,
/// say); byte redaction there would break the JSON, so the caller fails
/// closed instead.
fn json_document(env: &Env, value: &Value) -> Option<(Value, Vec<u8>)> {
    let safe = env.redactor.redact_value(value);
    let mut bytes = serde_json::to_vec_pretty(&safe).ok()?;
    bytes.push(b'\n');
    (!env.redactor.recognises_bytes(&bytes)).then_some((safe, bytes))
}

/// Whether a command line Clap refused asked for JSON: `--json` before any
/// `--`, or `PURVIEW_JSON=true` in `Env` unless `--plain` was given, as in
/// `output_format`.
fn json_requested(args: &[OsString], json_default: bool) -> bool {
    let flags: Vec<&OsString> = args.iter().skip(1).take_while(|arg| *arg != "--").collect();
    flags.iter().any(|arg| *arg == "--json")
        || (json_default && !flags.iter().any(|arg| *arg == "--plain"))
}

async fn run(
    env: &mut Env,
    output: &OutputOptions,
    globals: &Globals,
    command: Command,
) -> Result<Outcome> {
    match command {
        Command::Auth(auth) => match auth.command {
            AuthCommand::Login(login) => auth_login(env, output, globals, login).await,
            AuthCommand::Refresh => auth_refresh(env, output, globals).await,
            AuthCommand::Status => auth_status(env, output, globals).await,
            AuthCommand::List => auth_list(env, output),
            AuthCommand::Logout => auth_logout(env, output, globals).await,
        },
        Command::Case(CaseArgs {
            command: CaseCommand::Create(args),
        }) => {
            let mut command = commands::case::CaseCreate::new(
                commands::case::CaseCreateFlags {
                    topic: args.topic,
                    name: args.name,
                    requester: args.requester,
                    description: args.description,
                    reuse_existing: args.reuse_existing,
                },
                env.clock.now(),
            )?
            .expecting(args.digest.checked()?);
            write_command(env, output, globals, &mut command).await
        }
        Command::Case(CaseArgs {
            command: CaseCommand::Close(args),
        }) => {
            let wait = if args.wait {
                Some(poll::timing(
                    args.wait_timeout.as_deref(),
                    args.poll_interval.as_deref(),
                    commands::case::CLOSE_WAIT_TIMEOUT,
                )?)
            } else {
                None
            };
            let mut command =
                commands::case::CaseClose::new(CaseKey::parse(&args.case)?, args.any_case, wait)
                    .expecting(args.digest.checked()?);
            write_command(env, output, globals, &mut command).await
        }
        Command::Case(case) => {
            read_command(env, output, globals, ReadCommand::case(case.command)?).await
        }
        Command::Search(SearchArgs {
            command: SearchCommand::Create(args),
        }) => {
            let case = CaseKey::parse(&args.case)?;
            let agreed_terms = args.query.agreed.checked()?;
            let terms = args.query.terms.clone();
            let kql = built_query(&checked_query_flags(
                args.query.flags(),
                KqlText::Separators,
            )?)?;
            let mut command = commands::search::SearchCreate::new(
                commands::search::SearchCreateFlags {
                    case,
                    name: args.name,
                    kql,
                    agreed_terms,
                    description: args.description,
                    override_reason: if args.allow_generic {
                        args.reason
                    } else {
                        None
                    },
                    terms,
                    persons: args.persons,
                    teams: args.teams,
                    with_onedrive: args.with_onedrive,
                    sites: args.sites,
                },
                env.clock.now(),
            )?
            .expecting(args.digest.checked()?);
            write_command(env, output, globals, &mut command).await
        }
        Command::Search(SearchArgs {
            command:
                SearchCommand::Source(SourceArgs {
                    command: SourceCommand::Add(args),
                }),
        }) => {
            let mut command = commands::search::SourceAdd::new(
                CaseKey::parse(&args.case)?,
                SearchKey::parse(&args.search)?,
                args.person.as_deref(),
                args.team.as_deref(),
                args.onedrive,
                args.site.as_deref(),
            )?
            .expecting(args.digest.checked()?);
            write_command(env, output, globals, &mut command).await
        }
        Command::Search(search) => {
            read_command(env, output, globals, ReadCommand::search(search.command)?).await
        }
        Command::Hold(HoldArgs {
            command: HoldCommand::Create(args),
        }) => {
            let mut command = commands::hold_write::HoldCreate::new(
                commands::hold_write::HoldCreateFlags {
                    case: CaseKey::parse(&args.case)?,
                    name: args.name,
                    description: args.description,
                    requester: args.requester,
                    mail_flags: args.query.mail_flags(),
                    kql: args.query.built()?,
                    persons: args.persons,
                    teams: args.teams,
                    with_onedrive: args.with_onedrive,
                    sites: args.sites,
                },
                env.clock.now(),
            )?
            .expecting(args.digest.checked()?);
            write_command(env, output, globals, &mut command).await
        }
        Command::Hold(HoldArgs {
            command:
                HoldCommand::Source(HoldSourceArgs {
                    command: HoldSourceCommand::Add(args),
                }),
        }) => {
            let mut command = commands::hold_write::HoldSourceAdd::new(
                CaseKey::parse(&args.case)?,
                HoldKey::id(&args.hold_id)?,
                commands::hold_write::AddedSourceFlags {
                    person: args.person,
                    onedrive: args.onedrive,
                    team: args.team,
                    site: args.site,
                },
            )?
            .expecting(args.digest.checked()?);
            write_command(env, output, globals, &mut command).await
        }
        Command::Hold(HoldArgs {
            command: HoldCommand::Release(args),
        }) => {
            let wait = if args.wait {
                Some(poll::timing(
                    args.wait_timeout.as_deref(),
                    args.poll_interval.as_deref(),
                    commands::hold_release::RELEASE_WAIT_TIMEOUT,
                )?)
            } else {
                None
            };
            let HoldKey::Id(hold) = HoldKey::id(&args.hold_id)? else {
                return Err(PurviewError::message("--hold-id takes an id"));
            };
            let mut command =
                commands::hold_release::HoldRelease::new(CaseKey::parse(&args.case)?, hold, wait)
                    .expecting(args.digest.checked()?);
            write_command(env, output, globals, &mut command).await
        }
        Command::Hold(hold) => {
            read_command(env, output, globals, ReadCommand::hold(hold.command)?).await
        }
        Command::ReviewSet(ReviewSetArgs {
            command: ReviewSetCommand::Create(args),
        }) => {
            let name = commands::sent_text("--name", &args.name)?;
            if name.chars().count() > commands::review_set_write::NAME_MAX {
                return Err(PurviewError::message(format!(
                    "--name is longer than {} characters, the most a review set's name may have \
                     (Docs)",
                    commands::review_set_write::NAME_MAX
                )));
            }
            let description = args
                .description
                .map(|text| commands::sent_text("--description", &text))
                .transpose()?;
            let mut command = commands::review_set_write::ReviewSetCreate::new(
                CaseKey::parse(&args.case)?,
                name,
                description,
            )
            .expecting(args.digest.checked()?);
            write_command(env, output, globals, &mut command).await
        }
        Command::ReviewSet(ReviewSetArgs {
            command: ReviewSetCommand::Add(args),
        }) => {
            let ReviewSetKey::Id(set) = ReviewSetKey::id(&args.review_set_id)? else {
                return Err(PurviewError::message("--review-set-id takes an id"));
            };
            let reason = args
                .reason
                .map(|reason| commands::sent_text("--reason", &reason))
                .transpose()?;
            let mut command = commands::review_set_write::ReviewSetAdd::new(
                commands::review_set_write::AddFlags {
                    case: CaseKey::parse(&args.case)?,
                    set,
                    search: SearchKey::parse(&args.search)?,
                    teams_context: teams_context_choice(args.teams_context, args.no_teams_context)?,
                    partially_indexed: args.include_partially_indexed,
                    allow_generic: args.allow_generic,
                    allow_large: args.allow_large,
                    reason,
                    agreed_terms: args.agreed.checked()?,
                    expect_digest: args.digest.checked()?,
                    allow_concurrent: args.allow_concurrent,
                    after_running: args.after_running,
                    no_wait: args.no_wait,
                    no_download: args.no_download,
                    timing: poll::timing(
                        args.wait_timeout.as_deref(),
                        args.poll_interval.as_deref(),
                        poll::DEFAULT_WAIT_TIMEOUT,
                    )?,
                    out: args
                        .out
                        .map(|out| not_blank("--out", out).map(PathBuf::from))
                        .transpose()?,
                },
            );
            write_command(env, output, globals, &mut command).await
        }
        Command::ReviewSet(ReviewSetArgs {
            command: ReviewSetCommand::Export(args),
        }) => {
            let ReviewSetKey::Id(set) = ReviewSetKey::id(&args.review_set_id)? else {
                return Err(PurviewError::message("--review-set-id takes an id"));
            };
            let name = commands::sent_text("--name", &args.name)?;
            let description = args
                .description
                .map(|text| commands::sent_text("--description", &text))
                .transpose()?;
            let mut command = commands::review_set_export::ReviewSetExport::new(
                commands::review_set_export::ExportFlags {
                    case: CaseKey::parse(&args.case)?,
                    set,
                    name,
                    description,
                    format: args.format.into(),
                    expect_digest: args.digest.checked()?,
                    allow_concurrent: args.allow_concurrent,
                    after_running: args.after_running,
                    no_wait: args.no_wait,
                    no_download: args.no_download,
                    timing: poll::timing(
                        args.wait_timeout.as_deref(),
                        args.poll_interval.as_deref(),
                        poll::DEFAULT_WAIT_TIMEOUT,
                    )?,
                    out: args
                        .out
                        .map(|out| not_blank("--out", out).map(PathBuf::from))
                        .transpose()?,
                },
            );
            write_command(env, output, globals, &mut command).await
        }
        Command::ReviewSet(set) => {
            read_command(env, output, globals, ReadCommand::review_set(set.command)?).await
        }
        Command::Operation(operation) => {
            read_command(
                env,
                output,
                globals,
                ReadCommand::operation(operation.command)?,
            )
            .await
        }
        Command::Download(download) => {
            read_command(env, output, globals, ReadCommand::download(download)?).await
        }
        Command::Estimate(args) => {
            let override_reason = match (args.allow_generic, args.reason) {
                (true, Some(reason)) => Some(commands::sent_text("--reason", &reason)?),
                _ => None,
            };
            let mut command =
                commands::estimate::Estimate::new(commands::estimate::EstimateFlags {
                    case: CaseKey::parse(&args.case)?,
                    search: SearchKey::parse(&args.search)?,
                    override_reason,
                    agreed_terms: args.agreed.checked()?,
                    allow_concurrent: args.allow_concurrent,
                    after_running: args.after_running,
                    no_wait: args.no_wait,
                    no_download: args.no_download,
                    strict: args.strict,
                    timing: poll::timing(
                        args.wait_timeout.as_deref(),
                        args.poll_interval.as_deref(),
                        poll::DEFAULT_WAIT_TIMEOUT,
                    )?,
                    out: args
                        .out
                        .map(|out| not_blank("--out", out).map(PathBuf::from))
                        .transpose()?,
                })
                .expecting(args.digest.checked()?);
            write_command(env, output, globals, &mut command).await
        }
        Command::Report(args) => {
            let collect = commands::report::Collect::Report;
            let reason = args
                .reason
                .map(|reason| commands::sent_text("--reason", &reason))
                .transpose()?;
            let name = args
                .name
                .map(|name| commands::sent_text("--name", &name))
                .transpose()?;
            let mut command = commands::report::Report::new(commands::report::ReportFlags {
                collect,
                case: CaseKey::parse(&args.case)?,
                search: SearchKey::parse(&args.search)?,
                name,
                teams_context: teams_context_choice(args.teams_context, args.no_teams_context)?,
                allow_generic: args.allow_generic,
                allow_large: args.allow_large,
                reason,
                agreed_terms: args.agreed.checked()?,
                expect_digest: args
                    .expect_digest
                    .map(|digest| safety::expected_digest("--expect-digest", &digest))
                    .transpose()?,
                allow_concurrent: args.allow_concurrent,
                after_running: args.after_running,
                no_wait: args.no_wait,
                no_download: args.no_download,
                strict: args.strict,
                profile: args.profile,
                max_items: None,
                max_size: None,
                format: crate::model::requests::ExportFormat::Msg,
                partially_indexed: crate::model::requests::PartiallyIndexed::Excluded,
                extras: crate::model::requests::ExportExtras::default(),
                timing: poll::timing(
                    args.wait_timeout.as_deref(),
                    args.poll_interval.as_deref(),
                    poll::DEFAULT_WAIT_TIMEOUT,
                )?,
                out: args
                    .out
                    .map(|out| not_blank("--out", out).map(PathBuf::from))
                    .transpose()?,
            });
            write_command(env, output, globals, &mut command).await
        }
        Command::Export(ExportArgs {
            command: ExportCommand::Create(args),
        }) => {
            let collect = commands::report::Collect::Export;
            let extras = args.extras();
            if extras.any() && (args.max_items.is_some() || args.max_size.is_some()) {
                return Err(PurviewError::message(
                    "--max-items and --max-size cannot be used with --html-transcripts, \
                     --cloud-attachments, --folder-paths, --condense-paths, --friendly-names or \
                     --split-by-location: an export with any of them downloads its report part \
                     only, until one made by this tool has been observed; 'purview download' \
                     fetches the other parts",
                ));
            }
            if args.format == FormatArg::Pst
                && (args.max_items.is_some() || args.max_size.is_some())
            {
                return Err(PurviewError::message(
                    "--max-items and --max-size cannot be used with --format pst: a PST export \
                     downloads its report part only, until a PST export made by this tool has \
                     been observed; 'purview download' fetches the other parts",
                ));
            }
            let reason = args
                .reason
                .map(|reason| commands::sent_text("--reason", &reason))
                .transpose()?;
            let name = args
                .name
                .map(|name| commands::sent_text("--name", &name))
                .transpose()?;
            let mut command = commands::report::Report::new(commands::report::ReportFlags {
                collect,
                case: CaseKey::parse(&args.case)?,
                search: SearchKey::parse(&args.search)?,
                name,
                teams_context: teams_context_choice(args.teams_context, args.no_teams_context)?,
                allow_generic: args.allow_generic,
                allow_large: args.allow_large,
                reason,
                agreed_terms: args.agreed.checked()?,
                expect_digest: args
                    .expect_digest
                    .map(|digest| safety::expected_digest("--expect-digest", &digest))
                    .transpose()?,
                allow_concurrent: args.allow_concurrent,
                after_running: args.after_running,
                no_wait: args.no_wait,
                no_download: args.no_download,
                strict: args.strict,
                profile: false,
                max_items: args.max_items,
                max_size: args.max_size,
                format: args.format.into(),
                partially_indexed: match (args.include_partially_indexed, args.advanced_indexing) {
                    (false, _) => crate::model::requests::PartiallyIndexed::Excluded,
                    (true, false) => crate::model::requests::PartiallyIndexed::Included,
                    (true, true) => crate::model::requests::PartiallyIndexed::WithAdvancedIndexing,
                },
                extras,
                timing: poll::timing(
                    args.wait_timeout.as_deref(),
                    args.poll_interval.as_deref(),
                    poll::DEFAULT_WAIT_TIMEOUT,
                )?,
                out: args
                    .out
                    .map(|out| not_blank("--out", out).map(PathBuf::from))
                    .transpose()?,
            });
            write_command(env, output, globals, &mut command).await
        }
        Command::Kql(query) => kql(env, output, query),
        Command::Export(ExportArgs {
            command: ExportCommand::Read(args),
        }) => export_read(env, output, *args),
        Command::Export(ExportArgs {
            command: ExportCommand::Index(args),
        }) => export_index(env, output, args),
        Command::Export(ExportArgs {
            command: ExportCommand::Attachment(args),
        }) => export_attachment(env, output, args),
        Command::Export(ExportArgs {
            command: ExportCommand::Document(args),
        }) => export_document(env, output, args),
        Command::Parse(parse) => parse_zip(env, output, parse.command),
        Command::Version => version(env, output),
    }
}

/// `purview kql`: local. The query is built, and so checked as arguments,
/// before config.json is read.
fn kql(env: &mut Env, output: &OutputOptions, query: QueryArgs) -> Result<Outcome> {
    let agreed = query.agreed.checked()?;
    let kql = crate::kql::build::build(&query.flags())?;
    crate::output::selected_indices(&output.select, commands::kql::COLUMNS)?;
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let guard = crate::kql::GuardConfig::from_config(&stored.extra)?.with_agreed(&agreed);
    let produced = commands::kql::run(env, output, &kql, &guard)?;
    Ok(Outcome {
        exit_code: produced.exit_code,
        stdout_value: produced.document,
    })
}

/// `purview parse`: local. `--select` is checked, then config.json's
/// limits, then the zip is read.
fn parse_zip(env: &mut Env, output: &OutputOptions, command: ParseCommand) -> Result<Outcome> {
    use commands::parse::{LocationFilters, SubType, What};
    let (zip, op, what) = match command {
        ParseCommand::Items(args) => return parse_items(env, output, args),
        ParseCommand::Profile(args) => return parse_profile(env, output, args),
        ParseCommand::Coverage {
            zip,
            op,
            also,
            mailbox,
            all,
            allow_renamed,
        } => {
            let shown = CoverageOptions {
                mailbox,
                all,
                allow_renamed,
            };
            return parse_coverage(env, output, zip, op, also, shown);
        }
        ParseCommand::Locations {
            zip,
            op,
            top,
            with_hits,
            subtype,
        } => (
            zip,
            op,
            What::Locations(LocationFilters {
                top,
                with_hits,
                sub_type: subtype.map(|subtype| match subtype {
                    SubTypeArg::Primary => SubType::Primary,
                    SubTypeArg::Archive => SubType::Archive,
                    SubTypeArg::System => SubType::System,
                }),
            }),
        ),
        ParseCommand::Failures { zip, op } => (zip, op, What::Failures),
        ParseCommand::Summary { zip, op } => (zip, op, What::Summary),
    };
    if zip.as_os_str().is_empty() {
        return Err(PurviewError::message("<ZIP> was given an empty value"));
    }
    crate::output::selected_indices(&output.select, what.columns())?;
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let limits = crate::report::ReportLimits::from_config(&stored.extra)?;
    let zip = report_path(env, zip, op, &stored.extra, limits)?;
    let produced = commands::parse::run(env, output, &zip, limits, what)?;
    Ok(Outcome {
        exit_code: produced.exit_code,
        stdout_value: produced.document,
    })
}

/// The options of `parse coverage` beside its paths.
struct CoverageOptions {
    mailbox: Vec<String>,
    all: bool,
    allow_renamed: bool,
}

/// `purview parse coverage`: local. The paths, the addresses and
/// `--select` are checked before anything is read.
fn parse_coverage(
    env: &mut Env,
    output: &OutputOptions,
    zip: PathBuf,
    op: Option<String>,
    also: Vec<PathBuf>,
    shown: CoverageOptions,
) -> Result<Outcome> {
    let CoverageOptions {
        mailbox,
        all,
        allow_renamed,
    } = shown;
    if zip.as_os_str().is_empty() {
        return Err(PurviewError::message("<ZIP> was given an empty value"));
    }
    if also.iter().any(|path| path.as_os_str().is_empty()) {
        return Err(PurviewError::message("--also was given an empty value"));
    }
    let mailboxes = mailbox
        .into_iter()
        .map(|address| not_blank("--mailbox", address).map(|address| address.trim().to_owned()))
        .collect::<Result<Vec<String>>>()?;
    crate::output::selected_indices(&output.select, commands::parse::COVERAGE_COLUMNS)?;
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let limits = crate::report::ReportLimits::from_config(&stored.extra)?;
    let mut paths = vec![report_path(env, zip, op, &stored.extra, limits)?];
    paths.extend(also);
    let request = commands::parse::CoverageRequest {
        paths,
        mailboxes,
        all,
        allow_renamed,
    };
    let produced = commands::parse::coverage(env, output, &request, limits)?;
    Ok(Outcome {
        exit_code: produced.exit_code,
        stdout_value: produced.document,
    })
}

/// What a `parse` command reads: the path given, or, when an operation
/// follows it, that operation's downloaded report in the data directory
/// (`config.json`'s `defaults.data_dir`, else the platform's). Nothing is
/// looked up on the network, so the first value is then a case id.
fn report_path(
    env: &Env,
    zip: PathBuf,
    op: Option<String>,
    extra: &std::collections::BTreeMap<String, serde_json::Value>,
    limits: crate::report::ReportLimits,
) -> Result<PathBuf> {
    let Some(op) = op else {
        return Ok(zip);
    };
    let root = match data_root_setting(env, extra)? {
        Some(root) => root,
        None => crate::config::data_dir()?,
    };
    commands::parse::downloaded(&root, &zip, &op, limits)
}

impl ItemFilterArgs {
    /// The filters, checked: a blank value is refused, a sender is read as
    /// the rows' senders are, and the pattern is compiled.
    fn filters(self) -> Result<crate::report::items::Filters> {
        use crate::report::items::Filters;
        let optional = |flag: &str, value: Option<String>| -> Result<Option<String>> {
            value
                .map(|value| not_blank(flag, value).map(|value| value.trim().to_owned()))
                .transpose()
        };
        let addresses = |flag: &str, values: Vec<String>| -> Result<Vec<String>> {
            values
                .into_iter()
                .map(|value| {
                    // As the rows' senders are read: `Name <addr>` gives addr.
                    not_blank(flag, value).map(|value| crate::report::items::sender_address(&value))
                })
                .collect()
        };
        if let (Some(since), Some(until)) = (self.since, self.until) {
            if since > until {
                return Err(PurviewError::message("--since is after --until"));
            }
        }
        // The pattern is compiled as given: its spaces are part of it.
        let subject = self
            .subject_regex
            .map(|pattern| not_blank("--subject-regex", pattern))
            .transpose()?
            .map(|pattern| {
                regex::RegexBuilder::new(&pattern)
                    .size_limit(1 << 20)
                    .build()
                    // The pattern is not repeated.
                    .map_err(|_| {
                        PurviewError::message(
                            "--subject-regex is not a regular expression this tool can use",
                        )
                    })
            })
            .transpose()?;
        Ok(Filters {
            since: self.since,
            until: self.until,
            subject,
            class_prefix: optional("--class", self.class)?.map(|class| class.to_lowercase()),
            senders: addresses("--sender", self.sender)?,
            exclude_senders: addresses("--exclude-sender", self.exclude_sender)?,
            sender_domains: self
                .sender_domain
                .into_iter()
                .map(|domain| sender_domain_arg(&domain))
                .collect::<Result<_>>()?,
            workload: optional("--workload", self.workload)?
                .map(|workload| workload.to_lowercase()),
            include_copilot: self.include_copilot,
        })
    }
}

/// A `--sender-domain` value, trimmed and lowercased: at least two
/// dot-separated labels of ASCII letters, digits and hyphens, none empty or
/// starting or ending with a hyphen. Anything else, an address included, is
/// refused without repeating the value. Other scripts are refused because
/// Unicode letters include invisible fillers (U+3164), which would make a
/// domain silently match nothing.
fn sender_domain_arg(value: &str) -> Result<String> {
    explicit("--sender-domain", value)?;
    let domain = value.trim().to_ascii_lowercase();
    let label = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let labels: Vec<&str> = domain.split('.').collect();
    if domain.len() > 253 || labels.len() < 2 || !labels.iter().all(|part| label(part)) {
        return Err(PurviewError::message(
            "--sender-domain must be a domain such as contoso.example, not an address",
        ));
    }
    Ok(domain)
}

/// The Teams context choice of `report` and `export create`: exactly one of
/// the two flags, checked before sign-in, because a standing setting cannot
/// say whether a collection is for counting hits or for reading around them
/// (#45).
fn teams_context_choice(teams_context: bool, no_teams_context: bool) -> Result<bool> {
    match (teams_context, no_teams_context) {
        (true, false) => Ok(true),
        (false, true) => Ok(false),
        _ => Err(PurviewError::message(
            "Choose exactly one of --teams-context to include messages surrounding Teams hits \
             or --no-teams-context to collect hits without those surrounding messages.",
        )),
    }
}

/// `--max-unique`, or its default; zero is refused.
fn max_unique(value: Option<usize>) -> Result<usize> {
    let max_unique = value.unwrap_or(crate::report::items::DEFAULT_MAX_UNIQUE);
    if max_unique == 0 {
        return Err(PurviewError::message("--max-unique must be above zero"));
    }
    Ok(max_unique)
}

/// The output mode of a command that writes JSON Lines (`parse items`,
/// `export index`, `export read`): true for one `--json` document. These
/// commands have no table, so `--plain` is refused rather than ignored, and
/// `--jsonl` is refused with `--json`. A failure must print where the
/// output mode says, so the modes are never combined.
fn json_lines_output(output: &OutputOptions, jsonl: bool) -> Result<bool> {
    match output.format {
        crate::output::OutputFormat::Plain => Err(PurviewError::message(
            "--plain (or PURVIEW_PLAIN) asks for tab-separated rows, which this command does \
             not write; use --jsonl for JSON Lines or --json for one document",
        )),
        crate::output::OutputFormat::Json if jsonl => Err(PurviewError::message(
            "--jsonl and --json (or PURVIEW_JSON) ask for different output; give one",
        )),
        crate::output::OutputFormat::Json => Ok(true),
        crate::output::OutputFormat::Table => Ok(false),
    }
}

/// `purview parse items`: local. The flags are checked, then config.json's
/// limits, then the zip is read.
fn parse_items(env: &mut Env, output: &OutputOptions, args: ParseItemsArgs) -> Result<Outcome> {
    if args.zip.as_os_str().is_empty() {
        return Err(PurviewError::message("<ZIP> was given an empty value"));
    }
    if args.also.iter().any(|path| path.as_os_str().is_empty()) {
        return Err(PurviewError::message("--also was given an empty value"));
    }
    let filters = args.filters.filters()?;
    let max_unique = max_unique(args.max_unique)?;
    let json = json_lines_output(output, args.jsonl)?;
    if args.force_buffer && !json {
        return Err(PurviewError::message(
            "--force-buffer goes with --json, which writes one document",
        ));
    }
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let limits = crate::report::ReportLimits::from_config(&stored.extra)?;
    let request = commands::parse::ItemsRequest {
        zip: report_path(env, args.zip, args.op, &stored.extra, limits)?,
        also: args.also,
        filters,
        all_rows: args.all_rows,
        max_unique,
        json,
        force_buffer: args.force_buffer,
    };
    let produced = commands::parse::items(env, output, &request, limits)?;
    Ok(Outcome {
        exit_code: produced.exit_code,
        stdout_value: produced.document,
    })
}

/// `purview parse profile`: local. The flags and `--select` are checked,
/// then config.json's limits, `identity` and, without `--top`,
/// `defaults.top`, then the zip is read.
fn parse_profile(env: &mut Env, output: &OutputOptions, args: ParseProfileArgs) -> Result<Outcome> {
    use crate::report::profile::{self, Identity, Options};
    if args.zip.as_os_str().is_empty() {
        return Err(PurviewError::message("<ZIP> was given an empty value"));
    }
    if args.also.iter().any(|path| path.as_os_str().is_empty()) {
        return Err(PurviewError::message("--also was given an empty value"));
    }
    let filters = args.filters.filters()?;
    let max_unique = max_unique(args.max_unique)?;
    if args.top == Some(0) {
        return Err(PurviewError::message("--top must be above zero"));
    }
    crate::output::selected_indices(&output.select, commands::parse::PROFILE_COLUMNS)?;
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let limits = crate::report::ReportLimits::from_config(&stored.extra)?;
    let identity = Identity::from_config(&stored.extra)?;
    if args.merge_local_part && !identity.has_internal_domains() {
        return Err(PurviewError::message(
            "--merge-local-part merges senders only within identity.internal_domains, which \
             config.json does not set",
        ));
    }
    let top = match args.top {
        Some(top) => top,
        None => profile::top_setting(&stored.extra)?,
    };
    let request = commands::parse::ProfileRequest {
        zip: report_path(env, args.zip, args.op, &stored.extra, limits)?,
        also: args.also,
        filters,
        max_unique,
        identity,
        options: Options {
            top,
            bucket: args.bucket.into(),
            merge_local_part: args.merge_local_part,
        },
    };
    let produced = commands::parse::profile(env, output, &request, limits)?;
    Ok(Outcome {
        exit_code: produced.exit_code,
        stdout_value: produced.document,
    })
}

/// `purview export attachment`: local, no sign-in and no configuration
/// read.
fn export_attachment(
    env: &mut Env,
    output: &OutputOptions,
    args: ExportAttachmentArgs,
) -> Result<Outcome> {
    if blank_path(&args.zip) {
        return Err(PurviewError::message(
            "<ITEMS_ZIP> was given an empty value",
        ));
    }
    if blank_path(&args.out) {
        return Err(PurviewError::message("--out was given an empty value"));
    }
    // Looked up exactly as given: an entry name may end in white space, and
    // trimming could select another entry of the zip.
    let entry = not_blank("--entry", args.entry)?;
    let max_entry_bytes = max_entry_bytes(args.max_entry_bytes)?;
    // Parsed here rather than by Clap, whose error repeats the value.
    let index = match args.index {
        None => Vec::new(),
        Some(text) => not_blank("--index", text)?
            .trim()
            .split('.')
            .map(|number| number.parse().ok())
            .collect::<Option<Vec<usize>>>()
            .filter(|path| path.len() <= crate::msg::ATTACHED_LEVELS + 1)
            .ok_or_else(|| {
                PurviewError::message(
                    "--index must be a whole number from 0, or several joined by dots, such as \
                     2.1 for attachment 1 of the message attached at 2, for at most eight \
                     messages",
                )
            })?,
    };
    let item = args
        .item
        .map(|item| pst_item("--item", &item))
        .transpose()?;
    if item.is_some() != crate::export::join::is_pst_file(&entry) {
        return Err(PurviewError::message(
            "--item goes with an --entry that names a .pst file, and such an --entry needs it: \
             give the record's entry and item",
        ));
    }
    let request = crate::export::attachment::AttachmentRequest {
        zip: args.zip,
        entry,
        item,
        index,
        out: args.out,
        max_entry_bytes,
    };
    let produced = crate::export::attachment::run(env, output, &request)?;
    Ok(Outcome {
        exit_code: produced.exit_code,
        stdout_value: produced.document,
    })
}

/// `purview export document`: local, no sign-in and no configuration
/// read.
fn export_document(
    env: &mut Env,
    output: &OutputOptions,
    args: ExportDocumentArgs,
) -> Result<Outcome> {
    if blank_path(&args.zip) {
        return Err(PurviewError::message(
            "<ITEMS_ZIP> was given an empty value",
        ));
    }
    if blank_path(&args.out) {
        return Err(PurviewError::message("--out was given an empty value"));
    }
    let request = crate::export::document::DocumentRequest {
        zip: args.zip,
        // Looked up exactly as given, as for export attachment.
        entry: not_blank("--entry", args.entry)?,
        out: args.out,
        max_entry_bytes: max_entry_bytes(args.max_entry_bytes)?,
    };
    let produced = crate::export::document::run(env, output, &request)?;
    Ok(Outcome {
        exit_code: produced.exit_code,
        stdout_value: produced.document,
    })
}

/// Whether a path argument is empty or white space alone.
fn blank_path(path: &Path) -> bool {
    path.as_os_str().is_empty() || path.to_str().is_some_and(|text| text.trim().is_empty())
}

/// `--max-entry-bytes` of `export attachment` and `export document`: a size
/// above zero, by default `export read`'s.
fn max_entry_bytes(given: Option<String>) -> Result<u64> {
    match given {
        None => Ok(crate::export::read::DEFAULT_MAX_ENTRY_BYTES),
        Some(text) => crate::download::parse_size(&not_blank("--max-entry-bytes", text)?)
            .filter(|size| *size > 0)
            .ok_or_else(|| {
                PurviewError::message("--max-entry-bytes must be a size above zero, such as 64MiB")
            }),
    }
}

/// The matcher with `export read`'s `--near` terms at `--within` words.
/// Both flags go together and need `--match` or `--match-query`; the
/// distance is parsed here rather than by Clap, whose range error repeats
/// the value.
fn with_near(
    matcher: Option<crate::export::hits::Matcher>,
    near: &[String],
    within: Option<String>,
) -> Result<Option<crate::export::hits::Matcher>> {
    use crate::export::hits::MAX_WITHIN;
    if near.is_empty() && within.is_none() {
        return Ok(matcher);
    }
    let Some(matcher) = matcher else {
        return Err(PurviewError::message(
            "--near and --within go with --match or --match-query, whose terms they measure from",
        ));
    };
    let Some(within) = within else {
        return Err(PurviewError::message(
            "--near needs --within, the most words that may stand between a term and a --near \
             term",
        ));
    };
    if near.is_empty() {
        return Err(PurviewError::message(
            "--within goes with --near, the terms whose distance from a term it bounds",
        ));
    }
    let within = not_blank("--within", within)?
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|within| (1..=MAX_WITHIN).contains(within))
        .ok_or_else(|| {
            PurviewError::message(format!(
                "--within must be a whole number from 1 to {MAX_WITHIN}"
            ))
        })?;
    matcher.with_near(near, within).map(Some)
}

/// An item of a `.pst` file as a record's `item` gives it. The error does not
/// repeat the value.
fn pst_item(flag: &str, text: &str) -> Result<u32> {
    let text = text.trim();
    let hex = text.len() == 8 && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    hex.then(|| u32::from_str_radix(text, 16).ok())
        .flatten()
        .ok_or_else(|| {
            PurviewError::message(format!(
                "{flag} must be 8 hexadecimal digits, as a record's item gives them"
            ))
        })
}

/// `purview export read`: local, no sign-in and no configuration read.
fn export_read(env: &mut Env, output: &OutputOptions, args: ExportReadArgs) -> Result<Outcome> {
    use crate::export::join::is_pst_file;
    use crate::export::read::{
        ReadRequest, DEFAULT_JOBS, DEFAULT_MAX_BODY_CHARS, DEFAULT_MAX_ENTRY_BYTES, MAX_JOBS,
    };
    let blank = |path: &PathBuf| {
        path.as_os_str().is_empty() || path.to_str().is_some_and(|text| text.trim().is_empty())
    };
    if args.zips.iter().any(blank) {
        return Err(PurviewError::message(
            "<ITEMS_ZIP> was given an empty value",
        ));
    }
    let max_entry_bytes = match args.max_entry_bytes {
        None => DEFAULT_MAX_ENTRY_BYTES,
        Some(text) => crate::download::parse_size(&not_blank("--max-entry-bytes", text)?)
            .filter(|size| *size > 0)
            .ok_or_else(|| {
                PurviewError::message("--max-entry-bytes must be a size above zero, such as 64MiB")
            })?,
    };
    let max_body_chars = args.max_body_chars.unwrap_or(DEFAULT_MAX_BODY_CHARS);
    if max_body_chars == 0 {
        return Err(PurviewError::message("--max-body-chars must be above zero"));
    }
    // Parsed here rather than by Clap, whose range error repeats the value.
    let jobs = match args.jobs {
        None => DEFAULT_JOBS,
        Some(text) => not_blank("--jobs", text)?
            .parse::<usize>()
            .ok()
            .filter(|jobs| (1..=MAX_JOBS).contains(jobs))
            .ok_or_else(|| {
                PurviewError::message(format!(
                    "--jobs must be a whole number from 1 to {MAX_JOBS}"
                ))
            })?,
    };
    if args.report.iter().any(blank) {
        return Err(PurviewError::message("--report was given an empty value"));
    }
    let json = json_lines_output(output, args.jsonl)?;
    if args.force_buffer && !json {
        return Err(PurviewError::message(
            "--force-buffer goes with --json, which writes one document",
        ));
    }
    if args.cut_quoted && args.body != BodyArg::Text {
        return Err(PurviewError::message(
            "--cut-quoted cuts text bodies; it goes with --body text, the default",
        ));
    }
    let filters = args.filters.filters()?;
    // Entries and ids are compared as given, apart from surrounding spaces.
    let values = |flag: &str, values: Vec<String>| -> Result<std::collections::BTreeSet<String>> {
        values
            .into_iter()
            .map(|value| not_blank(flag, value).map(|value| value.trim().to_owned()))
            .collect()
    };
    // Entries are matched exactly as given: an entry name may end in white
    // space, and trimming could select another entry of the zip.
    let entries = args
        .entries
        .into_iter()
        .map(|value| not_blank("--entry", value))
        .collect::<Result<std::collections::BTreeSet<String>>>()?;
    let items = args
        .items
        .iter()
        .map(|item| pst_item("--item", item))
        .collect::<Result<std::collections::BTreeSet<u32>>>()?;
    if !items.is_empty() && !(entries.len() == 1 && entries.iter().all(|entry| is_pst_file(entry)))
    {
        return Err(PurviewError::message(
            "--item names an item of a .pst file; give that file, and no other entry, with --entry",
        ));
    }
    let immutable_ids = values("--immutable-id", args.immutable_ids)?;
    if args.report.is_empty() && (!filters.is_empty() || !immutable_ids.is_empty()) {
        return Err(PurviewError::message(
            "the filters and --immutable-id read the report's rows; give the report with --report",
        ));
    }
    let matcher = crate::export::hits::Matcher::new(
        &args.matches,
        args.match_query.as_deref(),
        &args.match_weak,
    )?;
    let matcher = with_near(matcher, &args.near, args.within)?;
    let options = crate::msg::ParseOptions {
        digest: false,
        body: match args.body {
            BodyArg::Text => crate::msg::BodyWanted::Text,
            BodyArg::Html => crate::msg::BodyWanted::Html,
            BodyArg::None => crate::msg::BodyWanted::None,
        },
        headers: args.headers,
        match_text: matcher.is_some(),
    };
    let request = ReadRequest {
        zips: args.zips,
        max_entry_bytes,
        max_body_chars,
        json,
        force_buffer: args.force_buffer,
        jobs,
        reports: args.report,
        options,
        cut_quoted: args.cut_quoted,
        thread_dedup: args.thread_dedup,
        dedup: args.dedup,
        filters,
        entries,
        items,
        immutable_ids,
        matcher,
    };
    let produced = crate::export::read::run(env, output, &request)?;
    Ok(Outcome {
        exit_code: produced.exit_code,
        stdout_value: produced.document,
    })
}

/// `purview export index`: local. The flags are checked, then
/// config.json's limits, then the zips are read.
fn export_index(env: &mut Env, output: &OutputOptions, args: ExportIndexArgs) -> Result<Outcome> {
    // A path of spaces alone is blank too.
    let blank = |path: &PathBuf| path.to_str().is_some_and(|text| text.trim().is_empty());
    if args.zips.iter().any(blank) {
        return Err(PurviewError::message(
            "<ITEMS_ZIP> was given an empty value",
        ));
    }
    if args.report.iter().any(blank) {
        return Err(PurviewError::message("--report was given an empty value"));
    }
    let json = json_lines_output(output, args.jsonl)?;
    if args.force_buffer && !json {
        return Err(PurviewError::message(
            "--force-buffer goes with --json, which writes one document",
        ));
    }
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let report_limits = crate::report::ReportLimits::from_config(&stored.extra)?;
    // Only the HTML entries are read, to count their messages.
    let items_limits =
        crate::zipread::ZipLimits::export(&stored.extra, crate::export::transcript::MAX_BYTES)?;
    let request = crate::export::index::IndexRequest {
        zips: args.zips,
        reports: args.report,
        json,
        force_buffer: args.force_buffer,
        include_copilot: args.include_copilot,
    };
    let produced = crate::export::index::run(env, output, &request, report_limits, items_limits)?;
    Ok(Outcome {
        exit_code: produced.exit_code,
        stdout_value: produced.document,
    })
}

/// A read command with its arguments checked, before any sign-in or
/// network call.
enum ReadCommand {
    CaseList(commands::case::ListFilters),
    CaseGet(CaseKey),
    /// The case and `--markdown`.
    CaseRecord(CaseKey, bool),
    SearchList(CaseKey),
    SearchGet(CaseKey, SearchKey),
    HoldList(CaseKey),
    HoldGet(CaseKey, HoldKey),
    ReviewSetList(CaseKey),
    ReviewSetGet(CaseKey, ReviewSetKey),
    OperationList(CaseKey, commands::operation::ListFilters),
    OperationGet(
        CaseKey,
        OperationId,
        Option<commands::operation::Wait>,
        bool,
    ),
    Download(commands::download::Request),
}

impl ReadCommand {
    /// The table columns of a list command, which `--select` must name.
    fn columns(&self) -> Option<&'static [&'static str]> {
        match self {
            Self::CaseList(_) => Some(commands::case::LIST_COLUMNS),
            Self::SearchList(_) => Some(commands::search::LIST_COLUMNS),
            Self::HoldList(_) => Some(commands::hold::LIST_COLUMNS),
            Self::ReviewSetList(_) => Some(commands::review_set::LIST_COLUMNS),
            Self::OperationList(..) => Some(commands::operation::LIST_COLUMNS),
            Self::Download(_) => Some(commands::download::COLUMNS),
            Self::CaseGet(_)
            | Self::CaseRecord(..)
            | Self::SearchGet(..)
            | Self::HoldGet(..)
            | Self::ReviewSetGet(..)
            | Self::OperationGet(..) => None,
        }
    }

    fn case(command: CaseCommand) -> Result<Self> {
        Ok(match command {
            CaseCommand::List(list) => Self::CaseList(commands::case::ListFilters {
                status: match list.status {
                    CaseStatusArg::Active => commands::case::StatusFilter::Active,
                    CaseStatusArg::Closing => commands::case::StatusFilter::Closing,
                    CaseStatusArg::Closed => commands::case::StatusFilter::Closed,
                    CaseStatusArg::All => commands::case::StatusFilter::All,
                },
                name: list
                    .name
                    .as_deref()
                    .map(|name| explicit("--name", name))
                    .transpose()?,
                created_before: list.created_before,
                created_after: list.created_after,
                mine: list.mine,
            }),
            CaseCommand::Get { case } => Self::CaseGet(CaseKey::parse(&case)?),
            CaseCommand::Record { case, markdown } => {
                Self::CaseRecord(CaseKey::parse(&case)?, markdown)
            }
            CaseCommand::Create(_) => {
                return Err(PurviewError::message("case create is a write command"))
            }
            CaseCommand::Close(_) => {
                return Err(PurviewError::message("case close is a write command"))
            }
        })
    }

    fn search(command: SearchCommand) -> Result<Self> {
        Ok(match command {
            SearchCommand::List { case } => Self::SearchList(CaseKey::parse(&case)?),
            SearchCommand::Get { case, search } => {
                Self::SearchGet(CaseKey::parse(&case)?, SearchKey::parse(&search)?)
            }
            SearchCommand::Create(_) | SearchCommand::Source(_) => {
                return Err(PurviewError::message("search create is a write command"))
            }
        })
    }

    fn hold(command: HoldCommand) -> Result<Self> {
        Ok(match command {
            HoldCommand::List { case } => Self::HoldList(CaseKey::parse(&case)?),
            HoldCommand::Get {
                case,
                hold,
                hold_id,
            } => {
                let case = CaseKey::parse(&case)?;
                let key = match (hold, hold_id) {
                    (_, Some(id)) => HoldKey::id(&id)?,
                    (Some(hold), None) => HoldKey::id_or_name(&hold)?,
                    (None, None) => {
                        return Err(PurviewError::message("hold get needs <hold> or --hold-id"))
                    }
                };
                Self::HoldGet(case, key)
            }
            HoldCommand::Create(_) | HoldCommand::Source(_) | HoldCommand::Release(_) => {
                return Err(PurviewError::message(
                    "hold create, hold source add and hold release are writes",
                ))
            }
        })
    }

    fn review_set(command: ReviewSetCommand) -> Result<Self> {
        Ok(match command {
            ReviewSetCommand::List { case } => Self::ReviewSetList(CaseKey::parse(&case)?),
            ReviewSetCommand::Get {
                case,
                review_set,
                review_set_id,
            } => {
                let case = CaseKey::parse(&case)?;
                let key = match (review_set, review_set_id) {
                    (_, Some(id)) => ReviewSetKey::id(&id)?,
                    (Some(set), None) => ReviewSetKey::id_or_name(&set)?,
                    (None, None) => {
                        return Err(PurviewError::message(
                            "review-set get needs <review-set> or --review-set-id",
                        ))
                    }
                };
                Self::ReviewSetGet(case, key)
            }
            ReviewSetCommand::Create(_)
            | ReviewSetCommand::Add(_)
            | ReviewSetCommand::Export(_) => {
                return Err(PurviewError::message(
                    "review-set create, review-set add and review-set export are writes",
                ))
            }
        })
    }

    fn download(args: DownloadArgs) -> Result<Self> {
        Ok(Self::Download(commands::download::Request {
            case: CaseKey::parse(&args.case)?,
            operation: valid::operation_id(&args.operation)?,
            // Checked for blankness, then kept as given: a leading or
            // trailing space can be part of a file or directory name.
            out: args
                .out
                .map(|out| not_blank("--out", out).map(PathBuf::from))
                .transpose()?,
            file: args
                .file
                .map(|file| not_blank("--file", file))
                .transpose()?,
            overwrite: args.overwrite,
            keep: commands::download::Keep::Every,
            just_submitted: false,
        }))
    }

    fn operation(command: OperationCommand) -> Result<Self> {
        Ok(match command {
            OperationCommand::List(list) => {
                let action = match list.action {
                    ActionArg::Any => commands::operation::ActionFilter::Any,
                    ActionArg::Estimate => commands::operation::ActionFilter::Estimate,
                    ActionArg::Report => commands::operation::ActionFilter::Report,
                    ActionArg::Export => commands::operation::ActionFilter::Export,
                };
                if action.needs_resolve() && !list.resolve {
                    return Err(PurviewError::ResolveRequired(
                        "--action report and --action export need --resolve: the operation list \
                         shows both item reports and exports as exportResult, so only a read of \
                         each operation tells them apart"
                            .to_owned(),
                    ));
                }
                Self::OperationList(
                    CaseKey::parse(&list.case)?,
                    commands::operation::ListFilters {
                        action,
                        status: list
                            .status
                            .as_deref()
                            .map(commands::operation::status_filter)
                            .transpose()?,
                        resolve: list.resolve,
                    },
                )
            }
            OperationCommand::Get(get) => {
                let case = CaseKey::parse(&get.case)?;
                let operation = valid::operation_id(&get.operation)?;
                let wait = if get.wait {
                    Some(commands::operation::Wait {
                        timing: poll::timing(
                            get.wait_timeout.as_deref(),
                            get.poll_interval.as_deref(),
                            poll::DEFAULT_WAIT_TIMEOUT,
                        )?,
                    })
                } else {
                    None
                };
                Self::OperationGet(case, operation, wait, get.check)
            }
        })
    }
}

/// Signs in, then runs a read command. A token that cannot be had is
/// reported as a broken sign-in, as in `auth status`.
async fn read_command(
    env: &mut Env,
    output: &OutputOptions,
    globals: &Globals,
    command: ReadCommand,
) -> Result<Outcome> {
    // Checked in every format, so that a typo fails the same way with or
    // without --json, before sign-in.
    if let Some(columns) = command.columns() {
        crate::output::selected_indices(&output.select, columns)?;
    }
    // The download settings in config.json are checked before sign-in.
    let download_setup = match &command {
        ReadCommand::Download(_) | ReadCommand::OperationGet(.., true) => {
            Some(download_setup(env)?)
        }
        _ => None,
    };
    let report_limits = match &command {
        ReadCommand::OperationGet(.., true) => {
            let dir = configuration_dir(env)?;
            let stored = load_config(env, &dir)?;
            Some(crate::report::ReportLimits::from_config(&stored.extra)?)
        }
        _ => None,
    };
    let record_options = match &command {
        ReadCommand::CaseRecord(_, markdown) => Some(record_options(env, output, *markdown)?),
        _ => None,
    };
    // `naming.marker`, shown by the hold and review-set commands for
    // information, is read before sign-in as the write commands read it.
    let marker = match &command {
        ReadCommand::HoldList(_)
        | ReadCommand::HoldGet(..)
        | ReadCommand::ReviewSetList(_)
        | ReadCommand::ReviewSetGet(..) => {
            let dir = configuration_dir(env)?;
            let stored = load_config(env, &dir)?;
            crate::naming::Naming::marker_from_config(&stored.extra)?
        }
        _ => String::new(),
    };
    let (account, credential) = signed_in(env, globals)?;
    let email = account.email.clone();
    let provider = Arc::new(token_provider(env, credential)?);
    let trace = open_trace(env, globals)?;
    let graph = Arc::new(graph_client(env, globals, provider.clone(), trace.clone())?);
    let download_context = download_setup
        .map(|setup| download_context(env, globals, provider, trace, setup))
        .transpose()?;
    let mut session = Session {
        env,
        output,
        graph,
        account,
        verbose: globals.verbose,
    };
    let produced = match &command {
        ReadCommand::CaseList(filters) => commands::case::list(&mut session, filters).await,
        ReadCommand::CaseGet(key) => commands::case::get(&mut session, key).await,
        ReadCommand::CaseRecord(key, _) => match &record_options {
            Some(options) => commands::record::run(&mut session, key, options).await,
            None => Err(PurviewError::message("the record settings were not read")),
        },
        ReadCommand::SearchList(case) => commands::search::list(&mut session, case).await,
        ReadCommand::SearchGet(case, search) => {
            commands::search::get(&mut session, case, search).await
        }
        ReadCommand::HoldList(case) => commands::hold::list(&mut session, case, &marker).await,
        ReadCommand::HoldGet(case, key) => {
            commands::hold::get(&mut session, case, key, &marker).await
        }
        ReadCommand::ReviewSetList(case) => {
            commands::review_set::list(&mut session, case, &marker).await
        }
        ReadCommand::ReviewSetGet(case, key) => {
            commands::review_set::get(&mut session, case, key, &marker).await
        }
        ReadCommand::OperationList(case, filters) => {
            commands::operation::list(&mut session, case, filters).await
        }
        ReadCommand::OperationGet(case, operation, wait, _) => {
            let check = match (&download_context, report_limits) {
                (Some(download), Some(limits)) => {
                    Some(commands::operation::Check { download, limits })
                }
                _ => None,
            };
            commands::operation::get(&mut session, case, operation, *wait, check).await
        }
        ReadCommand::Download(request) => match &download_context {
            Some(context) => commands::download::run(&mut session, request, context).await,
            None => Err(PurviewError::message("the download client was not set up")),
        },
    }
    .map_err(|error| {
        if error.is_token_unavailable() {
            error.context(format!(
                "getting a Graph token for {} (if the identity platform refused the refresh, \
                 sign in again with 'purview auth login')",
                sanitize(&email)
            ))
        } else {
            error
        }
    })?;
    Ok(Outcome {
        exit_code: produced.exit_code,
        stdout_value: produced.document,
    })
}

/// The settings of `case record`, checked before sign-in: `--markdown`
/// is a format of its own, the record has several tables, so `--select`
/// has no one table to choose from, and the data directory and report
/// limits come from `config.json` as `parse` takes them.
fn record_options(
    env: &mut Env,
    output: &OutputOptions,
    markdown: bool,
) -> Result<commands::record::Options> {
    if markdown && output.format != crate::output::OutputFormat::Table {
        return Err(PurviewError::message(
            "--markdown prints a Markdown document and cannot be combined with --json or --plain",
        ));
    }
    if !output.select.is_empty() {
        return Err(PurviewError::message(
            "--select (or PURVIEW_SELECT) chooses one table's columns, and case record prints \
             several; leave it out",
        ));
    }
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let limits = crate::report::ReportLimits::from_config(&stored.extra)?;
    let data_root = match data_root_setting(env, &stored.extra)? {
        Some(root) => root,
        None => crate::config::data_dir()?,
    };
    Ok(commands::record::Options {
        markdown,
        data_root,
        limits,
    })
}

/// The download client and settings for a command that downloads.
fn download_context(
    env: &Env,
    globals: &Globals,
    provider: Arc<StoredTokenProvider>,
    trace: Option<Arc<TraceSink>>,
    (limits, data_root): (crate::download::Limits, Option<PathBuf>),
) -> Result<commands::download::Context> {
    Ok(commands::download::Context {
        client: crate::download::DownloadClient::new(
            crate::download::DownloadSettings {
                rule: env.download_rule.clone(),
                resolve: env.download_resolve.clone(),
                idle_timeout: env.download_idle_timeout,
                verbose: globals.verbose,
                trace,
            },
            provider,
            env.redactor.clone(),
            env.clock.clone(),
        )?,
        limits,
        data_root,
        faults: env.download_faults.clone(),
    })
}

/// Runs one write command (`docs/SPEC.md` section 6.2). Before sign-in:
/// `--no-write`, then the command's own checks. Then the session must be
/// one that may write, before any network call. The command's preflight
/// sends only GETs; the plan is decided on, and only an approved plan is
/// sent, once.
async fn write_command(
    env: &mut Env,
    output: &OutputOptions,
    globals: &Globals,
    command: &mut dyn WriteCommand,
) -> Result<Outcome> {
    if globals.no_write {
        return Err(PurviewError::WriteRefused);
    }
    // A write prints a plan and a result, not a table, so it has no
    // columns to choose.
    if !output.select.is_empty() {
        return Err(PurviewError::message(
            "--select (or PURVIEW_SELECT) chooses table columns, and a write has none; leave it \
             out",
        ));
    }
    // The naming templates and the guard's lists are checked before
    // sign-in, as the settings every write may use, then the command's own
    // checks run with them.
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let settings = safety::WriteSettings {
        naming: crate::naming::Naming::from_config(&stored.extra)?,
        guard: crate::kql::GuardConfig::from_config(&stored.extra)?,
        // Read only by a command that reads report zips, so that a bad
        // `limits` setting does not stop the other writes.
        report: if command.downloads() {
            crate::report::ReportLimits::from_config(&stored.extra)?
        } else {
            crate::report::ReportLimits::from_config(&Default::default())?
        },
        volume: crate::report::volume::VolumeLimits::read(&stored.extra, command.volume_use())?,
        // Read only by a command that makes a profile, as for the others.
        profile: if command.profiles() {
            Some(safety::ProfileSettings {
                identity: crate::report::profile::Identity::from_config(&stored.extra)?,
                top: crate::report::profile::top_setting(&stored.extra)?,
            })
        } else {
            None
        },
        // Only `defaults.data_dir`, so that a bad download limit does not
        // stop a command that downloads nothing.
        data_root: if command.reads_data_root() {
            data_root_setting(env, &stored.extra)?
        } else {
            None
        },
    };
    command.check(&settings)?;
    // The download settings are checked before sign-in, as for download.
    let download_setup = if command.downloads() {
        Some(download_setup(env)?)
    } else {
        None
    };
    let (account, credential) = signed_in_with(env, globals, &dir, &stored)?;
    let email = account.email.clone();
    let may_write = crate::auth::graph_permissions(&credential.graph.scope)
        .contains(&crate::auth::SCOPE_READ_WRITE.to_ascii_lowercase());
    match credential.access {
        Some(Access::ReadWrite) if !may_write => {
            return Err(PurviewError::ReadOnlySession(format!(
                "the Graph token stored for {} does not grant eDiscovery.ReadWrite.All, so it \
                 cannot change Purview; nothing was sent. Grant the permission to the app \
                 registration, then sign in again",
                sanitize(&email)
            )))
        }
        Some(Access::ReadWrite) => {}
        Some(Access::ReadOnly) => {
            return Err(PurviewError::ReadOnlySession(format!(
                "{} signed in with --read-only, so it cannot change Purview; nothing was sent. \
                 Sign in again without --read-only to write",
                sanitize(&email)
            )))
        }
        None => {
            return Err(PurviewError::ReadOnlySession(format!(
                "the sign-in stored for {} does not record whether it may write (it was made by \
                 an earlier release), so it cannot change Purview; nothing was sent. Run \
                 'purview auth login' again to write; reading works as before",
                sanitize(&email)
            )))
        }
    }
    let provider = Arc::new(token_provider(env, credential)?);
    let trace = open_trace(env, globals)?;
    let graph = Arc::new(graph_client(env, globals, provider.clone(), trace.clone())?);
    let download = download_setup
        .map(|setup| download_context(env, globals, provider, trace, setup))
        .transpose()?;
    run_write(
        env,
        output,
        globals,
        &account,
        &graph,
        download.as_ref(),
        command,
    )
    .await
    .map_err(|error| {
        if error.is_token_unavailable() {
            error.context(format!(
                "getting a Graph token for {} (if the identity platform refused the refresh, \
                     sign in again with 'purview auth login')",
                sanitize(&email)
            ))
        } else {
            error
        }
    })
}

/// Preflight, decision, send and output for one signed-in write. The
/// command never sees `Env`: it gets a `Preflight` with the Graph client,
/// the signed-in account (shared, so it cannot change it) and stderr for
/// notices. The terminal state, the approval input and the prompt stay here.
async fn run_write(
    env: &mut Env,
    output: &OutputOptions,
    globals: &Globals,
    account: &AccountRecord,
    graph: &Arc<GraphClient>,
    download: Option<&commands::download::Context>,
    command: &mut dyn WriteCommand,
) -> Result<Outcome> {
    let json = matches!(output.format, OutputFormat::Json);
    let clock = env.clock.clone();
    let settings = ApprovalSettings {
        dry_run: globals.dry_run,
        yes: globals.yes,
        no_input: globals.no_input,
        interactive: env.stdin_is_terminal && env.stderr_is_terminal,
        expected_digest: command.expected_digest().map(str::to_owned),
    };
    let input = env.input.clone();
    let interrupt = env.interrupt.clone();
    let stderr_is_terminal = env.stderr_is_terminal;
    let redactor = env.redactor.clone();
    let planned = command
        .plan(&mut Preflight {
            graph,
            account,
            log: &mut env.stderr,
            verbose: globals.verbose,
            clock: clock.as_ref(),
            interrupt: interrupt.as_ref(),
            dry_run: globals.dry_run,
            stderr_is_terminal,
        })
        .await?;
    let plan = match planned {
        Planned::Write(plan) => plan,
        Planned::Stopped {
            exit_code,
            document,
            message,
        } => {
            return stopped_outcome(env, json, &redactor, exit_code, &document, &message);
        }
        Planned::Existing { result, notice } => {
            if json {
                let value =
                    output.untrusted_json_value(safety::existing_value(result), 1, &redactor)?;
                return Ok(Outcome::success(Some(value)));
            }
            writeln!(env.stdout, "{}", sanitize(&notice))?;
            let shown = redactor.redact_value(&crate::trace::redact_urls(&result, &redactor));
            let text = serde_json::to_string_pretty(&shown)?;
            writeln!(env.stdout, "{}", sanitize_multiline(&text))?;
            return Ok(Outcome::success(None));
        }
    };
    if !plan.account().eq_ignore_ascii_case(&account.email)
        || !plan.tenant().eq_ignore_ascii_case(&account.tenant_id)
    {
        return Err(PurviewError::message(
            "the write's plan names another account or tenant than the signed-in one; nothing \
             was sent",
        ));
    }
    // A blocked plan is shown by a dry run, and refused otherwise, before
    // anyone is asked.
    if let (Some(blocked), false) = (plan.blocked(), settings.dry_run) {
        return Err(blocked.error());
    }
    // A plan that is not the one --expect-digest names is never sent, and
    // no one is asked. A dry run shows it, as it shows a blocked plan, with
    // a warning.
    let mismatch = command
        .expected_digest()
        .is_some_and(|expected| expected != plan.digest());
    let decision = match (mismatch, settings.dry_run) {
        (true, false) => Decision::NotApplied(plan, NotApplied::DigestMismatch),
        (true, true) => Decision::DryRun(
            plan.with_warning(
                "the digest of this plan is not the one given with --expect-digest: a run would \
                 send nothing"
                    .into(),
            ),
        ),
        (false, _) => {
            safety::decide(
                plan,
                settings.clone(),
                input.as_ref(),
                &mut env.stderr,
                &redactor,
            )
            .await?
        }
    };
    match decision {
        Decision::DryRun(plan) => {
            if json {
                let value = output.untrusted_json_value_after(
                    safety::results_value(&plan, false, None),
                    1,
                    &redactor,
                    &plan.sent(),
                )?;
                return Ok(Outcome::success(Some(value)));
            }
            plan.write_text(&mut env.stdout, &redactor)?;
            writeln!(env.stdout, "Dry run: nothing was sent.")?;
            Ok(Outcome::success(None))
        }
        Decision::NotApplied(plan, reason) => {
            if json {
                // The whole document, whatever --results-only says: it is
                // not a success envelope. Built as one, then unwrapped,
                // keeping the notice that --wrap-untrusted adds.
                let options = OutputOptions {
                    results_only: false,
                    ..output.clone()
                };
                let mut envelope = options.untrusted_json_value_after(
                    safety::not_applied_value(&plan, reason),
                    1,
                    &redactor,
                    &plan.sent(),
                )?;
                let mut value = envelope["results"].take();
                if let (Some(notice), Some(object)) =
                    (envelope.get("untrustedNotice"), value.as_object_mut())
                {
                    object.insert("untrustedNotice".into(), notice.clone());
                }
                return Ok(Outcome {
                    exit_code: 3,
                    stdout_value: Some(value),
                });
            }
            // A declined plan was shown with the question.
            if reason != NotApplied::Declined {
                plan.write_text(&mut env.stderr, &redactor)?;
            }
            writeln!(env.stderr, "{}", reason.message())?;
            Ok(Outcome {
                exit_code: 3,
                stdout_value: None,
            })
        }
        Decision::Approved(write) => {
            if write.by_flag() && !json {
                write.plan().write_text(&mut env.stderr, &redactor)?;
            }
            let stopped = command
                .recheck_or_stop(&mut Preflight {
                    graph,
                    account,
                    log: &mut env.stderr,
                    verbose: globals.verbose,
                    clock: clock.as_ref(),
                    interrupt: interrupt.as_ref(),
                    dry_run: globals.dry_run,
                    stderr_is_terminal,
                })
                .await?;
            if let Some(Planned::Stopped {
                exit_code,
                document,
                message,
            }) = stopped
            {
                return stopped_outcome(env, json, &redactor, exit_code, &document, &message);
            }
            // A series sends its create, then each source request bound to
            // the search or hold the create made, once each, from this one
            // call site; the first source that does not succeed stops it.
            let source_request = matches!(
                write.route(),
                crate::routes::WriteRoute::AddSource(..)
                    | crate::routes::WriteRoute::AddHoldUserSource(..)
                    | crate::routes::WriteRoute::AddHoldSiteSource(..)
            );
            // Graph's text about a hold policy can quote its name, as a 409
            // that repeated a hold's name did (Observed, PR 8.0d).
            let release = matches!(write.route(), crate::routes::WriteRoute::ReleaseHold(..));
            // Graph's text about a review set's create can quote the name or
            // description sent, about an add the review set's or the
            // search's name, and about an export its output name or
            // description (`docs/SPEC.md` section 3.5).
            let review_set = match write.route() {
                crate::routes::WriteRoute::CreateReviewSet(_) => Some(Withheld::ReviewSet),
                crate::routes::WriteRoute::AddToReviewSet(..) => Some(Withheld::ReviewSetAdd),
                crate::routes::WriteRoute::ExportReviewSet(..) => Some(Withheld::ReviewSetExport),
                _ => None,
            };
            let (first, mut pending) = write.split_series();
            let mut queue = std::collections::VecDeque::from([first]);
            let mut created: Option<(safety::WritePlan, crate::graph::WriteResponse)> = None;
            let mut series = pending.as_ref().map(|pending| safety::SeriesOutcome {
                created: Err(safety::Unbound::NoId),
                sends: vec![safety::SourceSend::NotSent; pending.len()],
            });
            let mut next_source = 0;
            while let Some(request) = queue.pop_front() {
                let sent = graph.send_write(request, &mut env.stderr).await;
                if created.is_none() {
                    created = Some(match sent {
                        // Graph documents 204 for the release (Docs). Any
                        // other success is not that answer, so it is
                        // treated as an unclear outcome: one read, never a
                        // second request.
                        Ok((_, response)) if release && response.status != 204 => {
                            let error = PurviewError::WriteOutcomeUnknown {
                                reason: format!(
                                    "Graph answered HTTP {} to the release, where 204 is \
                                     documented, so whether it was applied is not known",
                                    response.status
                                ),
                                candidates: Vec::new(),
                                notes: Vec::new(),
                            };
                            return Err(unclear_write(
                                error, command, graph, account, env, globals,
                            )
                            .await);
                        }
                        Ok(sent) => sent,
                        Err(error) => {
                            // A command may tell one refusal apart, such as
                            // a hold name used in another case (409).
                            let error = match error {
                                error @ PurviewError::Graph(_) => command.refusal(error),
                                other => other,
                            };
                            // A named create can echo the list in its description,
                            // and a review set's create its name or description.
                            let error = if source_request || pending.is_some() {
                                without_graph_text(error, Withheld::Source)
                            } else if let Some(withheld) = review_set {
                                without_graph_text(error, withheld)
                            } else if release {
                                without_release_text(error)
                            } else {
                                error
                            };
                            return Err(unclear_write(
                                error, command, graph, account, env, globals,
                            )
                            .await);
                        }
                    });
                    let bound = match (pending.take(), &created) {
                        (Some(pending), Some((_, response))) => {
                            Some(pending.bind_sources(response))
                        }
                        _ => None,
                    };
                    if let (Some(bound), Some(series)) = (bound, series.as_mut()) {
                        series.created = bound.map(|(made, requests)| {
                            queue.extend(requests);
                            made
                        });
                    }
                    continue;
                }
                let Some(series) = series.as_mut() else {
                    break;
                };
                series.sends[next_source] = match sent {
                    Ok((_, response)) => safety::SourceSend::Sent {
                        status: response.status,
                    },
                    Err(PurviewError::WriteOutcomeUnknown { .. }) => safety::SourceSend::Unclear,
                    // Only Graph's own 4xx is a refusal; anything else
                    // failed before the request reached Graph.
                    Err(error @ PurviewError::Graph(_)) => {
                        let (code, status) = error.metadata();
                        safety::SourceSend::Refused {
                            code: code.to_owned(),
                            status,
                        }
                    }
                    Err(_) => safety::SourceSend::NotSent,
                };
                if !matches!(series.sends[next_source], safety::SourceSend::Sent { .. }) {
                    queue.clear();
                }
                next_source += 1;
            }
            let Some((plan, response)) = created else {
                return Err(PurviewError::message("the write runner sent nothing"));
            };
            let applied = command
                .applied(
                    &mut safety::After {
                        session: commands::Session {
                            env: &mut *env,
                            output,
                            graph: graph.clone(),
                            account: account.clone(),
                            verbose: globals.verbose,
                        },
                        download,
                        series,
                    },
                    response,
                )
                .await
                .map_err(|error| {
                    error.context("the write was applied, but its result could not be read")
                })?;
            let (result, reasons) = match applied {
                safety::Applied::Result { result, reasons } => (result, reasons),
                safety::Applied::Produced(produced) => {
                    return Ok(Outcome {
                        exit_code: produced.exit_code,
                        stdout_value: produced.document,
                    })
                }
            };
            print_applied(env, output, &redactor, &plan, result, reasons)
        }
    }
}

/// The outcome of a write that stopped before anything was sent: the whole
/// document, whatever --results-only says, since it is not a success
/// envelope, or the message on stderr.
fn stopped_outcome(
    env: &mut Env,
    json: bool,
    redactor: &crate::redact::Redactor,
    exit_code: i32,
    document: &Value,
    message: &str,
) -> Result<Outcome> {
    if json {
        return Ok(Outcome {
            exit_code,
            stdout_value: Some(redactor.redact_value(document)),
        });
    }
    writeln!(env.stderr, "{}", sanitize(message))?;
    Ok(Outcome {
        exit_code,
        stdout_value: None,
    })
}

/// Whose text a write's error leaves out, for its fixed wording.
#[derive(Debug, Clone, Copy)]
enum Withheld {
    /// A source request, or a create with sources: the address or URL.
    Source,
    /// A review set's create: its name or description.
    ReviewSet,
    /// An add to a review set: the review set's or the search's name.
    ReviewSetAdd,
    /// An export of a review set: its output name or description.
    ReviewSetExport,
}

impl Withheld {
    /// What Graph's message could quote, and what it is about.
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Self::Source => ("a source", "the address or URL sent"),
            Self::ReviewSet => ("a review set", "the name or description sent"),
            Self::ReviewSetAdd => (
                "an add to a review set",
                "the review set's or the search's name",
            ),
            Self::ReviewSetExport => (
                "an export of a review set",
                "the output name or description sent",
            ),
        }
    }

    /// What an unclear outcome leaves unknown.
    fn unknown(self) -> &'static str {
        match self {
            Self::ReviewSetExport => {
                "the export request was sent, but whether Graph started the export is not known"
            }
            _ => "the request was sent, but whether Graph applied it is not known",
        }
    }
}

/// The error of a request with Graph's own text removed: Graph's message
/// about a source can quote the address or URL sent, and about a review
/// set its name or description (`docs/SPEC.md` section 3.5), so only its
/// code and status are kept, with fixed wording for `withheld`.
fn without_graph_text(error: PurviewError, withheld: Withheld) -> PurviewError {
    let (about, quoted) = withheld.words();
    match error {
        PurviewError::Graph(mut details) => {
            details.message = format!(
                "Graph's message about {about} is not shown, because it can quote {quoted}"
            );
            PurviewError::Graph(details)
        }
        PurviewError::WriteOutcomeUnknown {
            candidates, notes, ..
        } => PurviewError::WriteOutcomeUnknown {
            reason: format!(
                "{} (Graph's message is not shown, because it can quote {quoted})",
                withheld.unknown()
            ),
            candidates,
            notes,
        },
        other => other,
    }
}

/// The error of a hold's release with Graph's own text removed: Graph's
/// message about a hold policy can quote its name, so only its code and
/// status are kept, and an unclear outcome gets a fixed reason.
fn without_release_text(error: PurviewError) -> PurviewError {
    match error {
        PurviewError::WriteOutcomeUnknown {
            candidates, notes, ..
        } => PurviewError::WriteOutcomeUnknown {
            reason: "the request was sent, but whether Graph applied it is not known (Graph's \
                     message is not shown, because it can quote the hold's text)"
                .to_owned(),
            candidates,
            notes,
        },
        other => commands::without_graph_message(other),
    }
}

/// The error of a write whose one request failed. After an unclear
/// outcome, reconciliation names what the write may have created.
async fn unclear_write(
    error: PurviewError,
    command: &mut dyn WriteCommand,
    graph: &Arc<GraphClient>,
    account: &AccountRecord,
    env: &mut Env,
    globals: &Globals,
) -> PurviewError {
    let clock = env.clock.clone();
    let interrupt = env.interrupt.clone();
    let stderr_is_terminal = env.stderr_is_terminal;
    let PurviewError::WriteOutcomeUnknown { reason, .. } = error else {
        return error;
    };
    let found = command
        .reconcile(&mut Preflight {
            graph,
            account,
            log: &mut env.stderr,
            verbose: globals.verbose,
            clock: clock.as_ref(),
            interrupt: interrupt.as_ref(),
            dry_run: globals.dry_run,
            stderr_is_terminal,
        })
        .await;
    // The error's code and status only: its message can hold text Graph
    // quoted back.
    let found = found.unwrap_or_else(|error| {
        let (code, status) = error.metadata();
        safety::Reconciled {
            candidates: Vec::new(),
            notes: vec![format!(
                "The check for what it may have created failed ({code}{})",
                if status == 0 {
                    String::new()
                } else {
                    format!(", HTTP {status}")
                }
            )],
        }
    });
    PurviewError::WriteOutcomeUnknown {
        reason,
        candidates: found.candidates,
        notes: found.notes,
    }
}

/// Prints the result of a write that ran: exit 0, or exit 4 with the
/// reasons as the envelope's `outcome`.
fn print_applied(
    env: &mut Env,
    output: &OutputOptions,
    redactor: &crate::redact::Redactor,
    plan: &safety::WritePlan,
    result: Value,
    reasons: Vec<Value>,
) -> Result<Outcome> {
    let json = matches!(output.format, OutputFormat::Json);
    let exit_code = if reasons.is_empty() { 0 } else { 4 };
    if json {
        // Exit 4 prints the whole envelope, whatever --results-only says,
        // so that the outcome has somewhere to go.
        let options = OutputOptions {
            results_only: output.results_only && reasons.is_empty(),
            ..output.clone()
        };
        let mut value = options.untrusted_json_value_after(
            safety::results_value(plan, true, Some(result)),
            1,
            redactor,
            &plan.sent(),
        )?;
        if let (false, Value::Object(object)) = (reasons.is_empty(), &mut value) {
            // A reason can quote Graph's message, which can hold a signed
            // URL: redacted as the rest of the document is.
            let outcome = serde_json::json!({"code": "Incomplete", "reasons": reasons});
            object.insert(
                "outcome".into(),
                redactor.redact_value(&crate::trace::redact_urls(&outcome, redactor)),
            );
        }
        return Ok(Outcome {
            exit_code,
            stdout_value: Some(value),
        });
    }
    writeln!(env.stdout, "Applied: purview {}", plan.command())?;
    let shown = redactor.redact_value(&crate::trace::redact_urls(&result, redactor));
    let text = serde_json::to_string_pretty(&shown)?;
    writeln!(env.stdout, "{}", sanitize_multiline(&text))?;
    for reason in &reasons {
        writeln!(
            env.stderr,
            "incomplete: {}",
            sanitize(&crate::redact::shown(
                reason["message"].as_str().unwrap_or_default(),
                redactor
            ))
        )?;
    }
    Ok(Outcome {
        exit_code,
        stdout_value: None,
    })
}

/// `value` unchanged, or the blank-value error `explicit` gives.
fn not_blank(flag: &str, value: String) -> Result<String> {
    explicit(flag, &value)?;
    Ok(value)
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn configuration_dir(env: &Env) -> Result<PathBuf> {
    config::config_dir(env.config_dir.as_deref())
}

fn load_config(env: &mut Env, dir: &Path) -> Result<Config> {
    Config::load(dir, &mut env.stderr).map_err(|error| error.context("loading config.json"))
}

/// `auth login`: device-code or browser sign-in, then both tokens stored. Arguments
/// are checked, and `--no-input` refused, before any network call.
async fn auth_login(
    env: &mut Env,
    output: &OutputOptions,
    globals: &Globals,
    login: AuthLogin,
) -> Result<Outcome> {
    // An explicit flag is checked first, blank included, and only an
    // absent one falls back to its variable.
    let client_flag = match login.client_id.as_deref() {
        Some(value) => Some(
            auth::validate_client_id(&explicit("--client-id", value)?)
                .map_err(|error| error.context("--client-id"))?,
        ),
        None => globals
            .client_id
            .as_deref()
            .map(auth::validate_client_id)
            .transpose()
            .map_err(|error| error.context("PURVIEW_CLIENT_ID"))?,
    };
    let tenant_flag = match login.tenant_id.as_deref() {
        Some(value) => Some(
            auth::validate_tenant_id(&explicit("--tenant-id", value)?)
                .map_err(|error| error.context("--tenant-id"))?,
        ),
        None => globals
            .tenant_id
            .as_deref()
            .map(auth::validate_tenant_id)
            .transpose()
            .map_err(|error| error.context("PURVIEW_TENANT_ID"))?,
    };
    if globals.no_input {
        return Err(PurviewError::message(
            "auth login is interactive (a person signs in in a browser) and --no-input was \
             given",
        ));
    }
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let accounts = config::list_accounts(&dir, &mut env.stderr)?;
    let wanted = globals
        .account
        .as_deref()
        .map(|requested| wanted_account(&accounts, requested))
        .transpose()?;
    let registration = login_registration(
        client_flag.as_deref(),
        tenant_flag.as_deref(),
        &stored,
        wanted.as_ref().map(|wanted| wanted.key.as_str()),
    )?;
    let reused = registration
        .saved_with
        .as_deref()
        .map(|email| format!(", as saved with {}", sanitize(email)))
        .unwrap_or_default();
    writeln!(
        env.stderr,
        "Signing in through app registration {} in tenant {}{reused}",
        registration.client_id, registration.tenant_id
    )?;
    let identity = IdentityClient::new(
        env.identity_base.clone(),
        &registration.client_id,
        &registration.tenant_id,
        env.identity_timeout,
        env.redactor.clone(),
    )?;
    let outcome = if login.browser {
        auth::login_browser(
            &identity,
            env.clock.as_ref(),
            login.read_only,
            env.browser.clone(),
            env.browser_timeout,
            &mut env.stderr,
        )
        .await
    } else {
        auth::login_device_code(
            &identity,
            env.clock.as_ref(),
            login.read_only,
            &mut env.stderr,
        )
        .await
    }
    .map_err(|error| error.context("sign-in failed"))?;
    let record = outcome.record;
    if let Some(wanted) = &wanted {
        if !wanted.is(&record) {
            return Err(PurviewError::message(format!(
                "the browser signed in as {}, which is not the account that --account or \
                 PURVIEW_ACCOUNT names; nothing was stored. Sign in as that account in the \
                 browser, or leave out --account and PURVIEW_ACCOUNT",
                sanitize(&record.email)
            )));
        }
    }
    store_login(env, &dir, &record, &outcome.credential, &registration).await?;
    let download_ready = outcome.credential.download.is_some();
    if let Some(refusal) = &outcome.download_refused {
        writeln!(
            env.stderr,
            "warning: no download token: the app has no consent for the Purview eDiscovery \
             permission eDiscovery.Download.Read ({}). Download commands will fail with \
             DownloadNotConsented until an administrator grants it and 'purview auth refresh' \
             succeeds",
            sanitize(&refusal.to_string())
        )?;
    }
    let graph_scope = outcome.credential.graph.scope.clone();
    if output.format == OutputFormat::Json {
        let result = json!({
            "account": record.email,
            "upn": record.upn,
            "tenantId": record.tenant_id,
            "clientId": record.client_id,
            "graphScope": graph_scope,
            "downloadReady": download_ready,
        });
        return Ok(Outcome::success(Some(output.json_value(&result, 1)?)));
    }
    let name = record
        .display_name
        .as_deref()
        .map(|name| format!("{} ", sanitize(name)))
        .unwrap_or_default();
    writeln!(
        env.stdout,
        "Signed in as {name}({})\nTenant: {}\nGraph scope: {}\nDownload token: {}",
        sanitize(&record.email),
        sanitize(&record.tenant_id),
        sanitize(&graph_scope),
        if download_ready {
            "stored"
        } else {
            "not issued"
        }
    )?;
    Ok(Outcome::success(None))
}

/// The account `--account` names for a sign-in. A stored account matches
/// by its key or recorded `upn`, as for every command; a name that matches
/// none is taken as the key of a signed-out account, whose saved
/// registration may still be reused.
#[derive(Debug)]
struct WantedAccount {
    requested: String,
    key: String,
    /// The stored account the name resolved to, if any.
    stored: Option<AccountRecord>,
}

impl WantedAccount {
    /// Whether the signed-in identity is the one asked for. A stored
    /// account is bound by its stable identifiers, the tenant and object
    /// ids recorded at its sign-in, because a name can match more than one
    /// identity (one account's `upn` can be another's address). A stored
    /// account recorded without them, and a name that matched no stored
    /// account, need the returned key or `upn` to be that name exactly.
    fn is(&self, record: &AccountRecord) -> bool {
        match &self.stored {
            Some(stored) if !stored.oid.is_empty() && !stored.tenant_id.is_empty() => {
                stored.oid.eq_ignore_ascii_case(&record.oid)
                    && stored.tenant_id.eq_ignore_ascii_case(&record.tenant_id)
            }
            Some(stored) => record.email.eq_ignore_ascii_case(&stored.email),
            None => record.matches(&self.requested),
        }
    }
}

fn wanted_account(accounts: &[AccountRecord], requested: &str) -> Result<WantedAccount> {
    let stored = match matching_accounts(accounts, requested)?.as_slice() {
        [only] => Some((*only).clone()),
        _ => None,
    };
    Ok(WantedAccount {
        requested: requested.to_owned(),
        key: stored.as_ref().map_or_else(
            || requested.to_ascii_lowercase(),
            |account| account.email.clone(),
        ),
        stored,
    })
}

/// The stored accounts `requested` names: the account whose key it is,
/// else the accounts whose recorded `upn` it is. Several are refused.
fn matching_accounts<'a>(
    accounts: &'a [AccountRecord],
    requested: &str,
) -> Result<Vec<&'a AccountRecord>> {
    let by_key: Vec<&AccountRecord> = accounts
        .iter()
        .filter(|account| account.email.eq_ignore_ascii_case(requested))
        .collect();
    let matches: Vec<&AccountRecord> = if by_key.is_empty() {
        accounts
            .iter()
            .filter(|account| account.matches(requested))
            .collect()
    } else {
        by_key
    };
    if matches.len() > 1 {
        return Err(PurviewError::message(format!(
            "the --account or PURVIEW_ACCOUNT value matches several signed-in accounts ({}); \
             pass the account's address",
            matches
                .iter()
                .map(|account| sanitize(&account.email))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    Ok(matches)
}

/// Stores a completed sign-in. The credential records the registration
/// that issued it, and every refresh uses that registration, so no order of
/// writes can pair tokens with the wrong app. The writes:
///
/// 1. The credential, replaced in place under its key. The old item is not
///    deleted first: on macOS that would discard its access list, and the
///    user would have to allow access again. If the store refuses the
///    write, the previous sign-in is left as it was. A failure the store
///    reports after the write took effect (a macOS label failure, a Windows
///    clean-up failure) may leave the new credential in place; on a first
///    sign-in everything under the key is then swept, and on a later one
///    the account file still names the previous sign-in, which refresh
///    checks against.
/// 2. `accounts/<email>.json`. If this fails on a first sign-in, the new
///    credential is removed again, so nothing is left that `auth list`
///    cannot show. On a later sign-in the old account file stays; if it
///    names another registration, `auth refresh` refuses and asks for a new
///    sign-in.
/// 3. `config.json`: the registration to offer at the next sign-in, and
///    the account as default when the default names no stored account. If
///    this fails, the account works, but a registration left in
///    `config.json` that differs makes `auth refresh` ask for a new
///    sign-in.
async fn store_login(
    env: &mut Env,
    dir: &Path,
    record: &AccountRecord,
    credential: &Credential,
    registration: &LoginRegistration,
) -> Result<()> {
    config::account_file_path(dir, &record.email)?;
    // Held from the ownership check to the last write or rollback, so a
    // concurrent sign-in under the same key cannot slip in between.
    let _lock = account_lock(env, &record.email).await?;
    let (first_sign_in, repair) = check_key_owner(env, dir, record)?;
    // The injected fault fires after the store has taken the write, as a
    // macOS label failure or a Windows clean-up failure does.
    let saved = if repair {
        credential.save_repairing(env.credentials.as_ref())
    } else {
        credential.save(env.credentials.as_ref())
    };
    if let Err(error) = saved.and_then(|()| fault(env, LoginWrite::Credential)) {
        return Err(credential_write_failed(
            env,
            &record.email,
            first_sign_in,
            error,
        ));
    }
    if let Err(error) = fault(env, LoginWrite::AccountFile)
        .and_then(|()| config::save_account(dir, record, &env.redactor))
    {
        if first_sign_in {
            return Err(remove_new_credential(
                env,
                &record.email,
                error.context("saving the account file"),
            ));
        }
        return Err(error.context(
            "saving the account file; the new tokens were stored, but the account file still \
             describes the previous sign-in. Run 'purview auth login' again",
        ));
    }
    // Read again, with the account list: the sign-in may have taken
    // minutes, and another command may have changed either.
    let mut stored = load_config(env, dir)?;
    let accounts = config::list_accounts(dir, &mut env.stderr)?;
    stored.set_client(
        &record.email,
        &registration.client_id,
        &registration.tenant_id,
    );
    let default_is_stored = accounts
        .iter()
        .any(|account| account.email.eq_ignore_ascii_case(&stored.default_account));
    if !default_is_stored {
        stored.default_account = record.email.clone();
    }
    fault(env, LoginWrite::Config)
        .and_then(|()| stored.save(dir, &env.redactor))
        .map_err(|error| {
            error.context(
                "saving config.json; the tokens and account file were stored, but config.json \
                 still names the previous registration or default. Run 'purview auth login' \
                 again",
            )
        })
}

/// Refuses to store a sign-in under a key that another identity owns, or
/// whose owner cannot be told. An address can be reassigned, or a rename
/// can land on a key another stored account holds; either way the key
/// keeps its owner until `auth logout` frees it. Each recorded id is
/// compared on its own:
///
/// - the account file at the exact key must be readable and record both
///   ids, each equal to the sign-in's; an unreadable, damaged or partly
///   recorded file counts as owned by someone else;
/// - a credential under the key that records an id different from the
///   sign-in's is someone else's;
/// - an unreadable credential, or one that records an id only partly,
///   counts as owned too, unless the account file matches this sign-in, in
///   which case the sign-in replaces (repairs) it.
///
/// Returns whether nothing at all is stored under the key (a first
/// sign-in), and whether the sign-in is authorised to repair a damaged
/// credential. The caller holds the account lock.
fn check_key_owner(env: &mut Env, dir: &Path, record: &AccountRecord) -> Result<(bool, bool)> {
    let same = |recorded: &str, signed_in: &str| {
        !recorded.trim().is_empty() && recorded.trim().eq_ignore_ascii_case(signed_in)
    };
    let file = config::read_account_file(dir, &record.email, &mut env.stderr);
    let (file_absent, file_matches) = match &file {
        Ok(None) => (true, false),
        Ok(Some(owner)) => (
            false,
            same(&owner.oid, &record.oid) && same(&owner.tenant_id, &record.tenant_id),
        ),
        Err(_) => (false, false),
    };
    let stored =
        Credential::stored_principal(env.credentials.as_ref(), &record.email, &env.redactor)?;
    let credential_ok = match &stored {
        StoredPrincipal::Absent => true,
        StoredPrincipal::Recorded { tid, oid } => {
            let differs = |recorded: &str, signed_in: &str| {
                !recorded.is_empty() && !recorded.eq_ignore_ascii_case(signed_in)
            };
            if differs(tid, &record.tenant_id) || differs(oid, &record.oid) {
                false
            } else if tid.is_empty() || oid.is_empty() {
                file_matches
            } else {
                true
            }
        }
        StoredPrincipal::Unreadable => file_matches,
    };
    if !(file_absent || file_matches) || !credential_ok {
        let key = sanitize(&record.email);
        return Err(PurviewError::message(format!(
            "the account key {key} belongs to another identity, or what is stored under it \
             cannot show whom it belongs to, so nothing was stored. If that address now belongs \
             to the identity that just signed in, run 'purview auth logout --account {key}' to \
             free the key, then sign in again"
        )));
    }
    let repair = file_matches && stored == StoredPrincipal::Unreadable;
    Ok((file_absent && stored == StoredPrincipal::Absent, repair))
}

/// After a credential write that reported a failure. The store may have
/// refused the write outright, or taken it and then failed (a macOS label
/// failure, a Windows clean-up failure). On a first sign-in, everything
/// under the key is swept, the primary entry and every chunk slot, whether
/// or not it can be read back; a sweep that fails is reported with the
/// logout command that finishes it.
fn credential_write_failed(
    env: &Env,
    email: &str,
    first_sign_in: bool,
    error: PurviewError,
) -> PurviewError {
    let error = error.context("storing the tokens");
    if !first_sign_in {
        return error.context(
            "the stored credential may or may not have been replaced; the account file still \
             describes the previous sign-in. Run 'purview auth login' again",
        );
    }
    remove_new_credential(env, email, error)
}

/// Sweeps what a failed first sign-in may have left under the key. If the
/// sweep fails, the error says how to finish it: `auth logout --account
/// <key>` removes whatever is under a key that has no account file.
fn remove_new_credential(env: &Env, email: &str, error: PurviewError) -> PurviewError {
    match delete_value(env.credentials.as_ref(), &token_key(email)) {
        Ok(()) => {
            error.context("nothing from this sign-in was kept; run 'purview auth login' again")
        }
        Err(removal) => {
            let key = sanitize(email);
            error.context(format!(
                "the new tokens may still be in the credential store, and removing them failed \
                 ({}); run 'purview auth logout --account {key}' to remove them",
                sanitize(&removal.to_string())
            ))
        }
    }
}

/// Takes the account lock for `email`, when `Env` has locks.
async fn account_lock(env: &Env, email: &str) -> Result<Option<CredentialLock>> {
    match &env.account_locks {
        Some(locks) => locks.lock(email).await.map(Some),
        None => Ok(None),
    }
}

/// The failure a test asked `Env` to inject at this write, if any.
fn fault(env: &Env, write: LoginWrite) -> Result<()> {
    if env.login_write_fault == Some(write) {
        return Err(PurviewError::message(format!(
            "injected failure at the {write:?} write"
        )));
    }
    Ok(())
}

/// Refuses a credential whose recorded app registration differs from the
/// one the account file or `config.json` names: a sign-in stopped part
/// way, and the account needs a new one.
fn check_registration(
    credential: &Credential,
    account: &AccountRecord,
    saved: Option<&ClientConfig>,
) -> Result<()> {
    let differs = |client_id: &str, tenant_id: &str| {
        (!client_id.trim().is_empty() && !client_id.eq_ignore_ascii_case(&credential.client_id))
            || (!tenant_id.trim().is_empty()
                && !tenant_id.eq_ignore_ascii_case(&credential.tenant_id))
    };
    let named_by = if differs(&account.client_id, &account.tenant_id) {
        Some("its account file")
    } else if saved.is_some_and(|client| differs(&client.client_id, &client.tenant_id)) {
        Some("config.json")
    } else {
        None
    };
    match named_by {
        Some(source) => Err(PurviewError::message(format!(
            "the tokens stored for {} were issued through another app registration than \
             {source} names, so an earlier sign-in did not finish; run 'purview auth login' \
             again",
            sanitize(&account.email)
        ))),
        None => Ok(()),
    }
}

#[derive(Debug, PartialEq)]
struct LoginRegistration {
    client_id: String,
    tenant_id: String,
    /// The stored account whose registration is reused, if any.
    saved_with: Option<String>,
}

/// The app registration to sign in through. `purview` ships with none, so
/// it comes from `--client-id` (or `PURVIEW_CLIENT_ID`) when given, and
/// otherwise from the registration saved at an earlier sign-in: the
/// `--account` named, else the default account, else the one registration
/// every saved account shares. The tenant follows the same order, with an
/// explicit tenant always winning. There is no `common` fallback: the app
/// is single-tenant.
fn login_registration(
    client_flag: Option<&str>,
    tenant_flag: Option<&str>,
    stored: &Config,
    account: Option<&str>,
) -> Result<LoginRegistration> {
    let missing_tenant = || {
        PurviewError::message(
            "no tenant id given and none is saved for this app registration; pass --tenant-id \
             <tenant-id> or set PURVIEW_TENANT_ID",
        )
    };
    if let Some(client_id) = client_flag {
        let tenant = match tenant_flag {
            Some(tenant) => tenant.to_owned(),
            None => auth::validate_tenant_id(
                &saved_tenant_for(stored, client_id, account)?.ok_or_else(missing_tenant)?,
            )
            .map_err(|error| error.context("the tenant saved for this app registration"))?,
        };
        return Ok(LoginRegistration {
            client_id: client_id.to_owned(),
            tenant_id: tenant,
            saved_with: None,
        });
    }
    let (email, client) = saved_registration(stored, account)?;
    let tenant = match tenant_flag {
        Some(tenant) => tenant.to_owned(),
        None => auth::validate_tenant_id(&client.tenant_id).map_err(|_| missing_tenant())?,
    };
    Ok(LoginRegistration {
        client_id: auth::validate_client_id(&client.client_id)
            .map_err(|error| error.context("the app registration saved in config.json"))?,
        tenant_id: tenant,
        saved_with: Some(email.to_owned()),
    })
}

/// The saved tenant for an explicitly given client id: the chosen or
/// default account's, when it used that app, else the one tenant every
/// account using that app shares. Several tenants are refused rather than
/// guessed.
fn saved_tenant_for(
    stored: &Config,
    client_id: &str,
    account: Option<&str>,
) -> Result<Option<String>> {
    let tenant_of = |client: &ClientConfig| {
        (client.client_id.eq_ignore_ascii_case(client_id))
            .then(|| non_empty(Some(&client.tenant_id)).map(str::to_owned))
            .flatten()
    };
    let preferred = non_empty(account).or(non_empty(Some(&stored.default_account)));
    if let Some(tenant) = preferred.and_then(|wanted| {
        stored
            .clients
            .iter()
            .find(|(email, _)| email.eq_ignore_ascii_case(wanted))
            .and_then(|(_, client)| tenant_of(client))
    }) {
        return Ok(Some(tenant));
    }
    let mut tenants: Vec<String> = stored.clients.values().filter_map(tenant_of).collect();
    tenants.sort_by_key(|tenant| tenant.to_ascii_lowercase());
    tenants.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    match tenants.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(only.clone())),
        // The saved values are not shown: config.json is free to hold
        // anything, and the remedy needs none of them.
        _ => Err(PurviewError::message(
            "that app registration is saved against several tenants; pass --tenant-id or \
             --account",
        )),
    }
}

fn saved_registration<'a>(
    stored: &'a Config,
    account: Option<&str>,
) -> Result<(&'a str, &'a ClientConfig)> {
    let usable = |(email, client): (&'a String, &'a ClientConfig)| {
        (!client.client_id.trim().is_empty()).then_some((email.as_str(), client))
    };
    let lookup = |wanted: &str| {
        stored
            .clients
            .iter()
            .find(|(email, _)| email.eq_ignore_ascii_case(wanted))
            .and_then(usable)
    };
    if let Some(account) = non_empty(account) {
        return lookup(account).ok_or_else(|| {
            PurviewError::message(
                "no app registration is saved for the --account or PURVIEW_ACCOUNT value; \
                 pass --client-id <application-client-id> and --tenant-id <tenant-id>",
            )
        });
    }
    if let Some(found) = non_empty(Some(&stored.default_account)).and_then(lookup) {
        return Ok(found);
    }
    let saved: Vec<_> = stored.clients.iter().filter_map(usable).collect();
    let first = saved.first().copied();
    let shared = first.filter(|(_, first)| {
        saved.iter().all(|(_, client)| {
            client.client_id.eq_ignore_ascii_case(&first.client_id)
                && client.tenant_id.eq_ignore_ascii_case(&first.tenant_id)
        })
    });
    shared.ok_or_else(|| {
        let reason = if saved.is_empty() {
            "no app registration given and none is saved from an earlier sign-in"
        } else {
            "no app registration given, and the saved accounts use different ones; choose with \
             --account"
        };
        PurviewError::message(format!(
            "{reason}; pass --client-id <application-client-id> and --tenant-id <tenant-id>, or \
             set PURVIEW_CLIENT_ID and PURVIEW_TENANT_ID"
        ))
    })
}

/// The one account a command acts as: `--account` (its key or recorded
/// `upn`, ignoring case), else the default account. There is no fallback
/// to another account (`docs/SPEC.md` section 4.2).
fn select_account(
    stored: &Config,
    accounts: &[AccountRecord],
    requested: Option<&str>,
) -> Result<AccountRecord> {
    if accounts.is_empty() {
        return Err(PurviewError::message(
            "no account is signed in; run 'purview auth login' first",
        ));
    }
    if let Some(requested) = non_empty(requested) {
        return match matching_accounts(accounts, requested)?.as_slice() {
            [only] => Ok((*only).clone()),
            _ => Err(PurviewError::message(
                "no signed-in account matches the --account or PURVIEW_ACCOUNT value; 'purview \
                 auth list' shows the accounts",
            )),
        };
    }
    accounts
        .iter()
        .find(|account| account.email.eq_ignore_ascii_case(&stored.default_account))
        .cloned()
        .ok_or_else(|| {
            PurviewError::message(format!(
                "no default account is set; pass --account with one of: {}",
                accounts
                    .iter()
                    .map(|account| sanitize(&account.email))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
}

/// The account a command acts as and its stored credential, checked
/// against the account file and `config.json` before anything is sent.
fn signed_in(env: &mut Env, globals: &Globals) -> Result<(AccountRecord, Credential)> {
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    signed_in_with(env, globals, &dir, &stored)
}

/// `signed_in` with `config.json` already read, so that a write uses one
/// reading for its settings and its account.
fn signed_in_with(
    env: &mut Env,
    globals: &Globals,
    dir: &Path,
    stored: &Config,
) -> Result<(AccountRecord, Credential)> {
    let dir = dir.to_path_buf();
    let accounts = config::list_accounts(&dir, &mut env.stderr)?;
    let account = select_account(stored, &accounts, globals.account.as_deref())?;
    let credential = Credential::load(env.credentials.as_ref(), &account.email, &env.redactor)?
        .ok_or_else(|| {
            PurviewError::message(format!(
                "no stored credential for {}; run 'purview auth login' again",
                sanitize(&account.email)
            ))
        })?;
    check_registration(&credential, &account, stored.client(&account.email))?;
    if !credential.belongs_to(&account.tenant_id, &account.oid) {
        let key = sanitize(&account.email);
        return Err(PurviewError::message(format!(
            "the tokens stored for {key} belong to another identity than its account file \
             records, so nothing was sent. Run 'purview auth logout --account {key}' to free the \
             key, then sign in again"
        )));
    }
    Ok((account, credential))
}

/// A token provider for `credential`, redeeming through the registration
/// it records.
fn token_provider(env: &Env, credential: Credential) -> Result<StoredTokenProvider> {
    Ok(StoredTokenProvider::new(
        &IdentityEndpoint {
            base: env.identity_base.clone(),
            request_timeout: env.identity_timeout,
        },
        env.credentials.clone(),
        env.redactor.clone(),
        env.clock.clone(),
        credential,
    )?
    .with_account_locks(env.account_locks.clone()))
}

/// The trace directory, opened when `--trace` was given, which prints its
/// warnings. The Graph and download clients share it.
fn open_trace(env: &mut Env, globals: &Globals) -> Result<Option<Arc<TraceSink>>> {
    Ok(match &globals.trace_dir {
        Some(dir) => {
            let trace = Arc::new(TraceSink::open(
                dir,
                env.redactor.clone(),
                env.clock.clone(),
                &mut env.stderr,
            )?);
            // For the summary that ends the run (`drive`).
            env.trace = Some(trace.clone());
            Some(trace)
        }
        None => None,
    })
}

/// The download limits and the data root from `config.json`
/// (`download.max_size`, `download.max_unknown_size`,
/// `defaults.data_dir`), else the defaults.
fn download_setup(env: &mut Env) -> Result<(crate::download::Limits, Option<PathBuf>)> {
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let limits = crate::download::Limits::from_config(&stored.extra)?;
    Ok((limits, data_root_setting(env, &stored.extra)?))
}

/// The data root: `defaults.data_dir` in `config.json`, else `Env`'s,
/// which is `None` for the platform's own.
fn data_root_setting(
    env: &Env,
    extra: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Result<Option<PathBuf>> {
    // A missing object and `null` both mean unset, as in `download`.
    let defaults = match extra.get("defaults") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Object(defaults)) => Some(defaults),
        Some(_) => {
            return Err(PurviewError::message(
                "config.json: defaults must be an object",
            ))
        }
    };
    let configured = match defaults.and_then(|defaults| defaults.get("data_dir")) {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(text)) if !text.trim().is_empty() => {
            Some(PathBuf::from(text))
        }
        Some(_) => {
            return Err(PurviewError::message(
                "config.json: defaults.data_dir must be a directory path or null",
            ))
        }
    };
    // The platform directory is looked up only when it is used, so --out
    // works where there is none.
    Ok(configured.or_else(|| env.data_dir.clone()))
}

/// The Graph client for a command.
fn graph_client(
    env: &mut Env,
    globals: &Globals,
    tokens: Arc<dyn crate::token::TokenProvider>,
    trace: Option<Arc<TraceSink>>,
) -> Result<GraphClient> {
    GraphClient::new(
        GraphSettings {
            base: env.graph_base.clone(),
            timeout: globals.timeout,
            verbose: globals.verbose,
            trace,
        },
        tokens,
        env.redactor.clone(),
        env.clock.clone(),
    )
}

/// Writes the provider's notes under `--verbose`.
fn log_token_notes(env: &mut Env, globals: &Globals, provider: &StoredTokenProvider) {
    use crate::token::TokenProvider;
    for note in provider.take_notes() {
        if globals.verbose {
            let _ = writeln!(env.stderr, "[verbose] {}", sanitize(&note));
        }
    }
}

/// `auth refresh`: both resources, with the scopes already stored.
async fn auth_refresh(env: &mut Env, output: &OutputOptions, globals: &Globals) -> Result<Outcome> {
    let (account, credential) = signed_in(env, globals)?;
    let provider = token_provider(env, credential)?;
    let refreshed = provider.refresh_all().await;
    log_token_notes(env, globals, &provider);
    let credential = refreshed
        .map_err(|error| error.context(format!("refreshing {}", sanitize(&account.email))))?;
    let download_expires = credential
        .download
        .as_ref()
        .map(|token| token.expires_at_text());
    if output.format == OutputFormat::Json {
        let result = json!({
            "account": account.email,
            "graphExpiresAt": credential.graph.expires_at_text(),
            "downloadExpiresAt": download_expires,
            "graphScope": credential.graph.scope,
        });
        return Ok(Outcome::success(Some(output.json_value(&result, 1)?)));
    }
    writeln!(
        env.stdout,
        "Refreshed {}\nGraph token expires: {}\nDownload token expires: {}\nGraph scope: {}",
        sanitize(&account.email),
        credential.graph.expires_at_text(),
        download_expires.as_deref().unwrap_or("not issued"),
        sanitize(&credential.graph.scope)
    )?;
    Ok(Outcome::success(None))
}

/// `auth status`: one Graph read, `GET /security/cases/ediscoveryCases?$top=1`,
/// proves the Graph token and the Purview role (`docs/SPEC.md` section
/// 3.5). Graph answering is `ok`, a 403 is `denied`, and any other failure
/// of the read is `unknown`, each with exit 0. A Graph token that cannot be
/// had (a refused refresh, a store write that failed) is the command's
/// error: the sign-in itself is broken, and a script that checks only the
/// exit code must see that. The download token's expiry is read from the
/// stored credential; that token is never sent.
async fn auth_status(env: &mut Env, output: &OutputOptions, globals: &Globals) -> Result<Outcome> {
    let (account, credential) = signed_in(env, globals)?;
    let provider = Arc::new(token_provider(env, credential)?);
    let trace = open_trace(env, globals)?;
    let graph = graph_client(env, globals, provider.clone(), trace)?;
    let probe = graph
        .get_page(&ReadRoute::Cases, &Query::new().top(1), &mut env.stderr)
        .await;
    log_token_notes(env, globals, &provider);
    let (role, detail) = match probe {
        Ok(_) => ("ok", None),
        Err(error) if error.is_token_unavailable() => {
            return Err(error.context(format!(
                "getting a Graph token for {} (if the identity platform refused the refresh, \
                 sign in again with 'purview auth login')",
                sanitize(&account.email)
            )));
        }
        Err(error) if error.graph_status() == Some(403) => ("denied", Some(error.to_string())),
        Err(error) => ("unknown", Some(error.to_string())),
    };
    let credential = provider.credential().await;
    let download = credential.download.as_ref();
    if output.format == OutputFormat::Json {
        let result = json!({
            "account": account.email,
            "upn": account.upn,
            "tenantId": credential.tenant_id,
            "clientId": credential.client_id,
            // The kind of session the credential records, which is what
            // the write commands go by; `null` when it records none.
            "access": credential.access.map(Access::as_str),
            "graphScope": credential.graph.scope,
            "graphExpiresAt": credential.graph.expires_at_text(),
            "downloadScope": download.map(|token| token.scope.clone()),
            "downloadExpiresAt": download.map(|token| token.expires_at_text()),
            "purviewRole": role,
            "purviewRoleDetail": detail,
        });
        return Ok(Outcome::success(Some(output.json_value(&result, 1)?)));
    }
    // A read-only session whose token still lists the write permission:
    // the identity platform grants every permission consented for the app,
    // whatever the sign-in asked for (Observed, `docs/auth.md`).
    let carries_write = crate::auth::graph_permissions(&credential.graph.scope)
        .contains(&crate::auth::SCOPE_READ_WRITE.to_ascii_lowercase());
    let session = if credential.access == Some(Access::ReadOnly) && carries_write {
        "\nSession: read-only. The token also carries eDiscovery.ReadWrite.All because the app \
         is consented for it; purview refuses every write in this session."
    } else {
        ""
    };
    writeln!(
        env.stdout,
        "Account: {}\nTenant: {}\nGraph scope: {}{session}\nGraph token expires: {}\nDownload \
         scope: {}\nDownload token expires: {}\nPurview role: {role}{}",
        sanitize(&account.email),
        sanitize(&credential.tenant_id),
        sanitize(&credential.graph.scope),
        credential.graph.expires_at_text(),
        download.map_or_else(|| "not issued".to_owned(), |token| sanitize(&token.scope)),
        download.map_or_else(
            || "not issued".to_owned(),
            |token| {
                if token.expires_at <= env.clock.now() {
                    format!(
                        "{} (expired; 'purview auth refresh' renews it)",
                        token.expires_at_text()
                    )
                } else {
                    token.expires_at_text()
                }
            }
        ),
        detail
            .map(|detail| format!(" ({})", sanitize(&detail)))
            .unwrap_or_default()
    )?;
    Ok(Outcome::success(None))
}

const ACCOUNT_COLUMNS: &[&str] = &["EMAIL", "NAME", "DEFAULT"];

/// `auth list`: the account files, with the default marked.
fn auth_list(env: &mut Env, output: &OutputOptions) -> Result<Outcome> {
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let accounts = config::list_accounts(&dir, &mut env.stderr)?;
    if output.format == OutputFormat::Json {
        return Ok(Outcome::success(Some(
            output.json_value(&accounts, accounts.len())?,
        )));
    }
    let rows: Vec<Vec<String>> = accounts
        .iter()
        .map(|account| {
            vec![
                account.email.clone(),
                account.display_name.clone().unwrap_or_default(),
                if account.email.eq_ignore_ascii_case(&stored.default_account) {
                    "*".to_owned()
                } else {
                    String::new()
                },
            ]
        })
        .collect();
    write_rows(&mut env.stdout, output, ACCOUNT_COLUMNS, &rows)?;
    Ok(Outcome::success(None))
}

/// `auth logout`: removes the selected account's credential and account
/// file. The saved app registration stays, so signing in again needs no
/// flags. A signed-out default is replaced by the first remaining account.
async fn auth_logout(env: &mut Env, output: &OutputOptions, globals: &Globals) -> Result<Outcome> {
    let dir = configuration_dir(env)?;
    let stored = load_config(env, &dir)?;
    let accounts = config::list_accounts(&dir, &mut env.stderr)?;
    // An explicitly named key that exists as a file or a store entry is
    // that key, before any `upn` matching: the printed remedy for an
    // orphan names its exact key, which may be another account's `upn`.
    let exact = match globals.account.as_deref() {
        Some(requested) => {
            let key = requested.to_ascii_lowercase();
            let path = config::account_file_path(&dir, &key)?;
            // Inspected without following links: a link is refused here,
            // before anything is deleted.
            let file_exists = match std::fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(PurviewError::message(
                        "the account file for the --account or PURVIEW_ACCOUNT value is a \
                         link; refusing to sign it out",
                    ));
                }
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => return Err(error.into()),
            };
            let exists = file_exists || entry_exists(env.credentials.as_ref(), &token_key(&key))?;
            exists.then_some(key)
        }
        None => None,
    };
    let email = match exact {
        Some(key) => key,
        None => select_account(&stored, &accounts, globals.account.as_deref())?.email,
    };
    // Checked before the lock is taken and before anything is removed.
    config::account_file_path(&dir, &email)?;
    let _lock = account_lock(env, &email).await?;
    // Read again under the lock: another command may have changed either.
    let stored = load_config(env, &dir)?;
    let accounts = config::list_accounts(&dir, &mut env.stderr)?;
    delete_value(env.credentials.as_ref(), &token_key(&email)).map_err(|error| {
        error.context(format!("deleting the credential for {}", sanitize(&email)))
    })?;
    config::remove_account(&dir, &email)?;
    if stored.default_account.eq_ignore_ascii_case(&email) {
        let mut stored = stored;
        stored.default_account = accounts
            .iter()
            .map(|account| account.email.clone())
            .find(|other| !other.eq_ignore_ascii_case(&email))
            .unwrap_or_default();
        stored
            .save(&dir, &env.redactor)
            .map_err(|error| error.context("saving config.json"))?;
    }
    if output.format == OutputFormat::Json {
        let result = json!({"account": email, "signedOut": true});
        return Ok(Outcome::success(Some(output.json_value(&result, 1)?)));
    }
    writeln!(env.stdout, "Signed out {}", sanitize(&email))?;
    Ok(Outcome::success(None))
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// `PURVIEW_BUILD_COMMIT` as it was when the crate was compiled. The
/// release workflow and `contrib/install.sh` set it; a build with the
/// variable unset or empty has no commit.
const BUILD_COMMIT: Option<&str> = option_env!("PURVIEW_BUILD_COMMIT");
/// Set by `build.rs` from Cargo's `TARGET`.
const BUILD_TARGET: &str = env!("PURVIEW_BUILD_TARGET");

/// `purview <version> <commit> <target>`, or the same three fields in the
/// JSON envelope. A build without a recorded commit prints `unknown` and
/// JSON `null`.
fn version(env: &mut Env, output: &OutputOptions) -> Result<Outcome> {
    let commit = BUILD_COMMIT.filter(|value| !value.is_empty());
    if output.format == OutputFormat::Json {
        let result = json!({
            "version": VERSION,
            "commit": commit,
            "target": BUILD_TARGET,
        });
        return Ok(Outcome::success(Some(output.json_value(&result, 1)?)));
    }
    writeln!(env.stdout, "{}", version_line())?;
    Ok(Outcome::success(None))
}

/// `purview <version> <commit> <target>`, as `purview version` and
/// `purview --version` print it.
fn version_line() -> String {
    let commit = BUILD_COMMIT.filter(|value| !value.is_empty());
    format!(
        "purview {VERSION} {} {}",
        sanitize(commit.unwrap_or("unknown")),
        sanitize(BUILD_TARGET)
    )
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn a_sender_domain_is_ascii_labels_only() {
        assert_eq!(
            sender_domain_arg(" Mail.Contoso.Example ").unwrap(),
            "mail.contoso.example"
        );
        for value in [
            "con\u{3164}toso.example",
            "\u{212a}.example",
            "a\u{200b}b.example",
            "a\u{2488}example",
            "bücher.example",
            "-a.example",
            "a..example",
            "example",
        ] {
            assert!(sender_domain_arg(value).is_err(), "{value:?}");
        }
    }

    fn with_vars(env: &mut Env, vars: &[(&str, &str)]) {
        for (name, value) in vars {
            env.vars.insert((*name).to_owned(), (*value).into());
        }
    }

    #[tokio::test]
    async fn version_runs_in_process_and_prints_three_fields() {
        let (env, captured) = Env::in_memory();
        let outcome = execute_with(env, ["purview", "version"]).await;
        assert_eq!(outcome, Outcome::success(None));
        let text = captured.stdout.text();
        let fields: Vec<&str> = text.trim_end().split(' ').collect();
        assert_eq!(fields.len(), 4, "{text:?}");
        assert_eq!(fields[..2], ["purview", VERSION]);
        assert_eq!(
            fields[2],
            BUILD_COMMIT
                .filter(|commit| !commit.is_empty())
                .unwrap_or("unknown")
        );
        assert_eq!(fields[3], BUILD_TARGET);
        assert!(captured.stderr.text().is_empty());
    }

    #[tokio::test]
    async fn version_json_is_returned_and_printed() {
        let (env, captured) = Env::in_memory();
        let outcome = execute_with(env, ["purview", "--json", "version"]).await;
        let value = outcome.stdout_value.expect("a JSON document");
        assert_eq!(value["count"], 1);
        assert_eq!(value["results"]["version"], VERSION);
        assert_eq!(value["results"]["target"], BUILD_TARGET);
        let printed: Value = serde_json::from_str(&captured.stdout.text()).unwrap();
        assert_eq!(printed, value);
    }

    #[tokio::test]
    async fn flag_defaults_come_from_env_vars_not_the_process() {
        let (mut env, captured) = Env::in_memory();
        with_vars(
            &mut env,
            &[("PURVIEW_JSON", "true"), ("PURVIEW_RESULTS_ONLY", "true")],
        );
        let outcome = execute_with(env, ["purview", "version"]).await;
        assert_eq!(outcome.exit_code, 0);
        let printed: Value = serde_json::from_str(&captured.stdout.text()).unwrap();
        assert_eq!(printed["version"], VERSION);
    }

    #[tokio::test]
    async fn a_format_flag_wins_over_the_other_formats_variable() {
        const KQL: [&str; 5] = [
            "kql",
            "--term",
            "orders-api",
            "--participant",
            "alex@contoso.example",
        ];
        // kql reads config.json, so each run gets an empty directory of its
        // own rather than the host's configuration.
        let run = |vars: &'static [(&'static str, &'static str)],
                   flags: &'static [&'static str]| async move {
            let dir = tempfile::tempdir().unwrap();
            let (mut env, captured) = Env::in_memory();
            env.config_dir = Some(dir.path().join("config"));
            with_vars(&mut env, vars);
            let mut argv = vec!["purview"];
            argv.extend_from_slice(flags);
            argv.extend_from_slice(&KQL);
            let outcome = execute_with(env, argv).await;
            assert_eq!(outcome.exit_code, 0, "{}", captured.stderr.text());
            captured.stdout.text()
        };
        let is_json = |text: &str| serde_json::from_str::<Value>(text).is_ok();
        assert!(!is_json(
            &run(&[("PURVIEW_JSON", "true")], &["--plain"]).await
        ));
        assert!(run(&[("PURVIEW_JSON", "true")], &["--plain"])
            .await
            .contains('\t'));
        assert!(is_json(
            &run(&[("PURVIEW_PLAIN", "true")], &["--json"]).await
        ));
        assert!(is_json(&run(&[("PURVIEW_JSON", "true")], &[]).await));
        assert!(is_json(
            &run(&[("PURVIEW_JSON", "true"), ("PURVIEW_PLAIN", "true")], &[]).await
        ));
        assert!(is_json(&run(&[], &["--plain", "--json"]).await));

        // An argument error follows the same rule.
        let (mut env, captured) = Env::in_memory();
        with_vars(&mut env, &[("PURVIEW_JSON", "true")]);
        let outcome = execute_with(env, ["purview", "--plain", "version", "--bogus"]).await;
        assert_eq!(outcome.exit_code, 1);
        assert!(captured.stdout.text().is_empty());
        assert!(captured.stderr.text().starts_with("Error: "));

        // So does an invalid variable, and a failure after parsing.
        for (vars, argv) in [
            (
                &[("PURVIEW_JSON", "true"), ("PURVIEW_PLAIN", "yes")][..],
                &["purview", "--plain", "version"][..],
            ),
            (
                &[("PURVIEW_JSON", "true")][..],
                &["purview", "--plain", "kql", "--term", "retention"][..],
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (mut env, captured) = Env::in_memory();
            env.config_dir = Some(dir.path().join("config"));
            with_vars(&mut env, vars);
            let outcome = execute_with(env, argv.to_vec()).await;
            assert_eq!(outcome.exit_code, 1, "{argv:?}");
            assert!(outcome.stdout_value.is_none(), "{argv:?}");
            assert!(
                captured.stderr.text().contains("Error: "),
                "{argv:?}: {}",
                captured.stderr.text()
            );
        }
    }

    #[tokio::test]
    async fn an_invalid_flag_variable_is_an_argument_error() {
        let (mut env, captured) = Env::in_memory();
        with_vars(&mut env, &[("PURVIEW_PLAIN", "yes")]);
        let outcome = execute_with(env, ["purview", "version"]).await;
        assert_eq!(outcome, Outcome::failure(None));
        let text = captured.stderr.text();
        assert_eq!(
            text.lines().next(),
            Some("Error: PURVIEW_PLAIN must be true or false"),
            "{text}"
        );
        assert!(
            text.contains("Usage: purview [OPTIONS] <COMMAND>"),
            "{text}"
        );
        assert!(captured.stdout.text().is_empty());
    }

    #[tokio::test]
    async fn an_invalid_flag_variable_still_answers_in_json_when_asked() {
        for args in [
            &["purview", "version"][..],
            &["purview", "version", "--bogus"][..],
        ] {
            let (mut env, captured) = Env::in_memory();
            with_vars(
                &mut env,
                &[("PURVIEW_JSON", "true"), ("PURVIEW_PLAIN", "yes")],
            );
            let outcome = execute_with(env, args.to_vec()).await;
            assert_eq!(outcome.exit_code, 1, "{args:?}");
            let printed: Value = serde_json::from_str(&captured.stdout.text()).unwrap();
            assert_eq!(Some(&printed), outcome.stdout_value.as_ref(), "{args:?}");
            assert_eq!(printed["error"]["code"], "CommandFailed");
            assert!(captured.stderr.text().is_empty(), "{args:?}");
        }
    }

    #[tokio::test]
    async fn a_secret_outside_a_json_string_fails_closed_with_valid_output() {
        // "1" matches the count; the error document has no 1 in it.
        let (env, captured) = Env::in_memory();
        env.redactor.register("1");
        let outcome = execute_with(env, ["purview", "--json", "version"]).await;
        assert_eq!(outcome.exit_code, 1);
        let printed: Value = serde_json::from_str(&captured.stdout.text()).unwrap();
        assert_eq!(Some(&printed), outcome.stdout_value.as_ref());
        assert!(printed["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("refusing to print the result"));

        // With "0" too, the error document cannot be printed either: it goes
        // to stderr and stdout stays empty.
        let (env, captured) = Env::in_memory();
        env.redactor.register("1");
        env.redactor.register("0");
        let outcome = execute_with(env, ["purview", "--json", "version"]).await;
        assert_eq!(outcome, Outcome::failure(None));
        assert!(captured.stdout.text().is_empty());
        assert!(captured
            .stderr
            .text()
            .starts_with("Error: refusing to print the result"));
    }

    #[tokio::test]
    async fn an_unknown_flag_under_json_is_one_error_document() {
        let (env, captured) = Env::in_memory();
        let outcome = execute_with(env, ["purview", "version", "--bogus", "--json"]).await;
        assert_eq!(outcome.exit_code, 1);
        let printed: Value = serde_json::from_str(&captured.stdout.text()).unwrap();
        assert_eq!(Some(&printed), outcome.stdout_value.as_ref());
        assert_eq!(printed["error"]["code"], "CommandFailed");
        assert_eq!(printed["error"]["status"], 0);
        let message = printed["error"]["message"].as_str().unwrap();
        assert!(
            message.starts_with("an argument that this command does not take"),
            "{message}"
        );
        assert!(captured.stderr.text().is_empty());
    }

    #[tokio::test]
    async fn wait_on_a_command_that_waits_by_default_is_explained() {
        let said = "this command waits by default and takes no --wait; leave it out, or give \
                    --no-wait to submit and stop";
        for command in [
            &["estimate"][..],
            &["report", "--no-teams-context"],
            &["export", "create", "--teams-context"],
        ] {
            let mut args = vec!["purview"];
            args.extend_from_slice(command);
            args.extend_from_slice(&["case", "search", "--wait"]);
            let (env, captured) = Env::in_memory();
            let outcome = execute_with(env, args).await;
            assert_eq!(outcome, Outcome::failure(None));
            let text = captured.stderr.text();
            assert_eq!(
                text.lines().next(),
                Some(format!("Error: {said}").as_str()),
                "{text}"
            );
            assert!(text.contains("Usage: purview "), "{text}");
        }
        // Under --json it is the one error document.
        let (env, captured) = Env::in_memory();
        let outcome =
            execute_with(env, ["purview", "--json", "estimate", "c", "s", "--wait"]).await;
        assert_eq!(outcome.exit_code, 1);
        let printed: Value = serde_json::from_str(&captured.stdout.text()).unwrap();
        assert!(printed["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with(said));
        assert!(captured.stderr.text().is_empty());
        // A value given to it is not repeated.
        let (env, captured) = Env::in_memory();
        execute_with(env, ["purview", "estimate", "c", "s", "--wait=now"]).await;
        let text = captured.stderr.text();
        assert!(text.starts_with(&format!("Error: {said}")), "{text}");
        assert!(!text.contains("now"), "{text}");
        // Any other spelling gets the general refusal, which repeats no
        // word of the input.
        for args in [
            &["purview", "estimate", "c", "s", "--waits"][..],
            &["purview", "estimate", "c", "s", "--wait-timeouts"],
            &["purview", "version", "--secret-value"],
        ] {
            let (env, captured) = Env::in_memory();
            let outcome = execute_with(env, args.iter().copied()).await;
            assert_eq!(outcome, Outcome::failure(None));
            let text = captured.stderr.text();
            assert!(
                text.starts_with("Error: an argument that this command does not take"),
                "{args:?} {text}"
            );
            let word = args.last().copied().unwrap();
            assert!(!text.contains(word) && !text.contains("waits by"), "{text}");
        }
    }

    #[tokio::test]
    async fn a_flag_of_another_command_is_named_but_not_its_value() {
        // `--teams-context` belongs to report, `--wait` to case close and
        // operation get.
        for (args, flag) in [
            (
                &["purview", "estimate", "c", "s", "--teams-context"][..],
                "--teams-context",
            ),
            (&["purview", "version", "--wait"], "--wait"),
            (&["purview", "case", "list", "--strict=hunter2"], "--strict"),
            // After `--`, a flag of the command itself is a stray word.
            (
                &["purview", "operation", "get", "c", "o", "--", "--check"],
                "--check",
            ),
            // Clap's own flags count too.
            (&["purview", "version", "--", "--help"], "--help"),
        ] {
            let (env, captured) = Env::in_memory();
            let outcome = execute_with(env, args.iter().copied()).await;
            assert_eq!(outcome, Outcome::failure(None));
            let text = captured.stderr.text();
            assert!(
                text.starts_with(&format!(
                    "Error: {flag} is not accepted here; it is a flag of this tool, so check \
                     which command takes it, and that it comes before any --"
                )),
                "{args:?} {text}"
            );
            assert!(!text.contains("hunter2"), "{text}");
        }
        // Under --json the message is the same.
        let (env, captured) = Env::in_memory();
        execute_with(
            env,
            ["purview", "--json", "kql", "--term", "x", "--no-download"],
        )
        .await;
        let printed: Value = serde_json::from_str(&captured.stdout.text()).unwrap();
        assert!(printed["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("--no-download is not accepted here; it is a flag of this tool"));
    }

    #[tokio::test]
    async fn a_human_argument_error_starts_with_error_and_keeps_usage() {
        let (env, captured) = Env::in_memory();
        let outcome = execute_with(env, ["purview", "version", "--bogus"]).await;
        assert_eq!(outcome, Outcome::failure(None));
        let text = captured.stderr.text();
        assert_eq!(
            text.lines().next(),
            Some("Error: an argument that this command does not take (not repeated here); quote a value that holds spaces"),
            "{text}"
        );
        assert!(text.contains("Usage: purview version"), "{text}");
        assert!(!text.contains("error: "), "{text}");
    }

    #[tokio::test]
    async fn a_missing_command_is_an_error_then_the_help() {
        let (env, captured) = Env::in_memory();
        let outcome = execute_with(env, ["purview"]).await;
        assert_eq!(outcome.exit_code, 1);
        let text = captured.stderr.text();
        assert_eq!(text.lines().next(), Some("Error: a command is required"));
        assert!(text.contains("Commands:"), "{text}");
        assert!(captured.stdout.text().is_empty());
    }

    #[tokio::test]
    async fn help_is_success_on_stdout() {
        let (env, captured) = Env::in_memory();
        let outcome = execute_with(env, ["purview", "--help"]).await;
        assert_eq!(outcome.exit_code, 0);
        assert!(captured.stdout.text().contains("version"));
        assert!(captured.stderr.text().is_empty());
    }

    #[tokio::test]
    async fn json_errors_are_redacted_as_values_and_stay_valid() {
        let secret = "canary\"refresh\\0001";
        for json in [true, false] {
            let (env, captured) = Env::in_memory();
            env.redactor.register(secret);
            let mut args = vec!["purview", secret];
            if json {
                args.push("--json");
            }
            let outcome = execute_with(env, args).await;
            assert_eq!(outcome.exit_code, 1);
            let stdout = captured.stdout.text();
            let stderr = captured.stderr.text();
            assert!(!stdout.contains("canary") && !stderr.contains("canary"));
            if json {
                let printed: Value = serde_json::from_str(&stdout).unwrap();
                assert_eq!(Some(&printed), outcome.stdout_value.as_ref());
                let message = printed["error"]["message"].as_str().unwrap();
                // Clap's unexpected word is not repeated at all.
                assert!(message.contains("does not take"), "{message}");
            } else {
                assert!(stderr.contains("does not take"), "{stderr}");
            }
        }
    }

    /// The error printer redacts a secret that JSON escaping would hide
    /// from byte matching, in both forms. No argument error repeats a value
    /// any more, so the printer is driven directly.
    #[test]
    fn the_error_printer_redacts_escaped_secrets_in_both_forms() {
        let secret = "canary\"refresh\\0001";
        for json in [true, false] {
            let (mut env, captured) = Env::in_memory();
            env.redactor.register(secret);
            let error = PurviewError::message(format!("failed near {secret} here"));
            let outcome = Printer::default().fail(&mut env, json, &error);
            assert_eq!(outcome.exit_code, 1);
            env.stdout.finish().unwrap();
            env.stderr.finish().unwrap();
            let stdout = captured.stdout.text();
            let stderr = captured.stderr.text();
            assert!(!stdout.contains("canary") && !stderr.contains("canary"));
            if json {
                let printed: Value = serde_json::from_str(&stdout).unwrap();
                assert_eq!(Some(&printed), outcome.stdout_value.as_ref());
                let message = printed["error"]["message"].as_str().unwrap();
                assert!(message.contains("[redacted]"), "{message}");
            } else {
                assert!(stderr.contains("[redacted]"), "{stderr}");
            }
        }
    }

    /// A stream that fails on write, on flush, or neither, and records what
    /// reached it.
    #[derive(Clone)]
    struct Faulty {
        fail_write: bool,
        fail_flush: bool,
        /// Bytes accepted before writes start failing.
        accept: usize,
        written: Arc<Mutex<Vec<u8>>>,
    }

    impl Faulty {
        fn new(fail_write: bool, fail_flush: bool) -> Self {
            Self {
                fail_write,
                fail_flush,
                accept: 0,
                written: Arc::default(),
            }
        }

        fn accepting(accept: usize) -> Self {
            Self {
                accept,
                ..Self::new(true, false)
            }
        }

        fn text(&self) -> String {
            String::from_utf8(self.written.lock().unwrap().clone()).unwrap()
        }
    }

    impl Write for Faulty {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            let mut written = self.written.lock().unwrap();
            if self.fail_write {
                let room = self.accept.saturating_sub(written.len());
                if room == 0 {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
                }
                let taken = room.min(buffer.len());
                written.extend_from_slice(&buffer[..taken]);
                return Ok(taken);
            }
            written.extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.fail_flush {
                return Err(io::Error::other("flush refused"));
            }
            Ok(())
        }
    }

    async fn run_with_stdout(stdout: Faulty, args: &[&str]) -> (Outcome, String) {
        let stderr = Faulty::new(false, false);
        let env = Env::with_writers(Box::new(stdout), Box::new(stderr.clone()));
        let outcome = execute_with(env, args.to_vec()).await;
        (outcome, stderr.text())
    }

    #[tokio::test]
    async fn a_failed_stdout_write_exits_1_and_reports_once() {
        for args in [
            &["purview", "version", "--json"][..],
            &["purview", "version"][..],
            &["purview", "--help"][..],
            &["purview", "version", "--bogus", "--json"][..],
        ] {
            for stdout in [
                Faulty::new(true, false),
                Faulty::new(true, true),
                Faulty::accepting(9),
            ] {
                let (outcome, stderr) = run_with_stdout(stdout, args).await;
                assert_eq!(outcome, Outcome::failure(None), "{args:?}");
                assert_eq!(
                    stderr, "Error: could not write to standard output: closed\n",
                    "{args:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_failed_stdout_flush_exits_1() {
        for args in [
            &["purview", "version", "--json"][..],
            &["purview", "--help"][..],
        ] {
            let stdout = Faulty::new(false, true);
            let (outcome, stderr) = run_with_stdout(stdout.clone(), args).await;
            assert_eq!(outcome.exit_code, 1, "{args:?}");
            assert!(stderr.contains("flush refused"), "{args:?}: {stderr}");
            assert!(!stdout.text().is_empty(), "{args:?}");
        }
    }

    #[test]
    fn json_is_requested_by_flag_before_a_double_dash_or_by_the_default() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(json_requested(&args(&["purview", "x", "--json"]), false));
        assert!(!json_requested(&args(&["purview", "--", "--json"]), false));
        assert!(!json_requested(&args(&["--json"]), false));
        assert!(json_requested(&args(&["purview"]), true));
        assert!(!json_requested(&args(&["purview", "--plain", "x"]), true));
        assert!(json_requested(
            &args(&["purview", "x", "--", "--plain"]),
            true
        ));
        assert!(json_requested(
            &args(&["purview", "--plain", "--json"]),
            true
        ));
    }

    #[test]
    fn flag_variables_accept_only_true_false_or_empty() {
        let vars = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
                .collect::<BTreeMap<_, _>>()
        };
        assert_eq!(
            FlagDefaults::from_vars(&vars(&[])),
            Ok(FlagDefaults::default())
        );
        assert_eq!(
            FlagDefaults::from_vars(&vars(&[("PURVIEW_JSON", "true"), ("PURVIEW_PLAIN", "")])),
            Ok(FlagDefaults {
                json: true,
                ..FlagDefaults::default()
            })
        );
        assert!(FlagDefaults::from_vars(&vars(&[("PURVIEW_JSON", "1")])).is_err());
        assert!(FlagDefaults::from_vars(&vars(&[("PURVIEW_JSON", "TRUE")])).is_err());
    }
}
