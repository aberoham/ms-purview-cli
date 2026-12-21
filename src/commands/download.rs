//! `purview download <case> <op>` (`docs/SPEC.md` sections 3.5 and 4.7).
//!
//! The operation is read again for current `downloadUrl` values. Every
//! file is then planned before any download request: its local name, and
//! whether its target is absent, already a verified download, a file that
//! no trusted entry reaches and that must be compared with a fresh
//! download (recorded as recovered only when the two are byte for byte the
//! same), or a file that needs `--overwrite`. A refusal while planning
//! stops the command before any request. The comparisons run next; one
//! whose download the server refuses (a 4xx other than 401 and 403, such
//! as an expired link) leaves that file kept with no entry and an exit-4
//! reason, and the run goes on. Then
//! the files are fetched one at a time, each recorded in `manifest.json`
//! as soon as it is published. Errors name a file by its position among
//! the files to download, never by its local name, which is made from the
//! tenant's.
//!
//! A file with no name, no `downloadUrl` or one the host rule refuses is
//! left out with a `FileNotDownloadable` reason, and the others are still
//! downloaded; such a reason, or an operation that finished without
//! succeeding, makes the command exit 4 with every path it wrote.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use url::Url;

use super::{case_id, shown, Produced, Session};
use crate::download::manifest::{Entry, Manifest};
use crate::download::{
    self, check_zip, digest_file, names, DirLock, DownloadClient, DownloadFaults, DownloadableFile,
    Limits,
};
use crate::error::{PurviewError, Result};
use crate::model::valid::CaseKey;
use crate::model::wire::{Action, FileRecord, OperationDetail, Source};
use crate::output::{sanitize, write_rows, OutputFormat};
use crate::routes::{CaseId, OperationId, Query, ReadRoute};

/// The age from which a 400 on an item report's or export's file gets the
/// advice to make new files. Refusals were seen from two to three weeks
/// after the operation, in field use (Observed); the exact cut-off is not
/// known. Files younger than two weeks downloaded, so two weeks is the
/// youngest age at which the advice matches what was seen (Derived).
const EXPIRY_MIN_AGE: chrono::TimeDelta = chrono::TimeDelta::days(14);

/// Why an add's files carry `declaredSize`: Graph's `size` for them is not
/// the file's length, which is checked against Content-Length instead.
pub const DECLARED_SIZE_NOTE: &str =
    "declaredSize is the size Graph gives an add to a review set's file; it is not the file's \
     length, which was about 5% of it while declaredSize was about the search estimate's indexed \
     size (Observed, PR 10.2), so the download is checked against Content-Length instead";

/// Why nothing of an operation is downloaded whose type is a review set's
/// export and whose action is not.
const MIXED_REVIEW_SET_EXPORT: &str =
    "the operation's type is an export of a review set and its action is not, so its files could \
     be taken as a search's report; nothing was downloaded";

/// Why an operation whose action and type disagree about being an add to
/// a review set is refused before anything is planned or downloaded.
pub const MIXED_ADD: &str =
    "the operation's action and its type disagree about whether it is an add to a review set, \
     so its files' sizes cannot be checked; nothing was downloaded";

/// The table `download` prints.
pub const COLUMNS: &[&str] = &["STATUS", "SIZE", "PATH"];

/// The checked arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub case: CaseKey,
    pub operation: OperationId,
    pub out: Option<PathBuf>,
    /// A server file name, matched exactly.
    pub file: Option<String>,
    pub overwrite: bool,
    /// Which named files may be fetched at all.
    pub keep: Keep,
    /// The operation was submitted by this run, so a 400 on its files gets
    /// no advice to run it again: its files are new.
    pub just_submitted: bool,
}

/// Which of an operation's named files a fetch may download. A file with
/// no name is reported as not downloadable whatever this says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// Every file: `download`, and `export create`, whose parts are what
    /// it collects.
    Every,
    /// Every file but an export's content parts (`Items.….zip` and
    /// `PSTs.….zip`, `action::is_content_part`): an estimate's or item
    /// report's evidence.
    NoItems,
    /// Only the `Reports-…` files: an export's evidence.
    Reports,
}

impl Keep {
    /// Whether a file named `name` may be fetched.
    pub fn allows(self, name: &str) -> bool {
        match self {
            Self::Every => true,
            Self::NoItems => !super::action::is_content_part(name),
            Self::Reports => !super::action::is_content_part(name) && name.starts_with("Reports-"),
        }
    }
}

/// What the command downloads with, beyond the session.
pub struct Context {
    pub client: DownloadClient,
    pub limits: Limits,
    /// The root below which `cases/<case>/<op>/` is made when `--out` is
    /// not given; `None` for the platform's local data directory, which is
    /// looked up only then.
    pub data_root: Option<PathBuf>,
    pub faults: DownloadFaults,
}

/// What happened to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Downloaded,
    AlreadyDownloaded,
    Recovered,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Downloaded => "downloaded",
            Self::AlreadyDownloaded => "alreadyDownloaded",
            Self::Recovered => "recovered",
        }
    }
}

/// One file written or found already downloaded.
pub struct Done {
    pub server_name: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    /// For an add to a review set, the `size` Graph gave, which is not the
    /// file's length (`DownloadableFile::declared_size`).
    pub declared_size: Option<u64>,
    /// The file's place among the files to download, from 1, and how many
    /// there are: the numbering every message about it uses.
    pub position: usize,
    pub of: usize,
    status: Status,
}

impl Done {
    /// Whether the file still has the length and SHA-256 its download or
    /// comparison verified. Readers that reopen it by path check this
    /// after reading, so that a file replaced meanwhile is not taken.
    pub fn unchanged(&self) -> bool {
        digest_file(&self.path)
            .is_ok_and(|(bytes, sha256)| bytes == self.bytes && sha256 == self.sha256)
    }

    /// `downloaded`, `alreadyDownloaded` or `recovered`.
    pub fn status(&self) -> &'static str {
        self.status.as_str()
    }
}

/// One file's plan. `position` is the file's place among those to
/// download, from 1, which errors name it by.
enum Plan {
    Fetch {
        file: DownloadableFile,
        name: String,
        replace: bool,
        position: usize,
    },
    /// A file is at the target, but no entry that can be trusted reaches
    /// it: download the file again and compare.
    Compare {
        file: DownloadableFile,
        name: String,
        position: usize,
    },
    Done(Done),
    /// A comparison the server refused, such as on an expired link: the
    /// file found is kept, with no entry, and an exit-4 reason says so.
    Unverified,
}

pub async fn run(
    session: &mut Session<'_>,
    request: &Request,
    context: &Context,
) -> Result<Produced> {
    let case = case_id(&session.graph, &request.case, &mut session.env.stderr).await?;
    let route = ReadRoute::Operation(case, request.operation.clone());
    let body = session
        .graph
        .get(&route, &Query::new(), &mut session.env.stderr)
        .await?;
    let record = crate::poll::checked(body, &route)?;
    if !record.status.is_terminal() {
        return Err(PurviewError::message(format!(
            "operation {} is {}, so its files are not ready; wait for it with 'purview operation \
             get {case} {} --wait'",
            request.operation,
            sanitize(&shown(session, record.status.as_str())),
            request.operation
        )));
    }
    super::operation::warn_invalid_counts(
        &session.env.redactor.clone(),
        &mut session.env.stderr,
        std::iter::once(&record),
    );
    // One listener for the whole run; Ctrl-C abandons the file in flight,
    // whose temporary file is removed, and keeps the files already
    // published.
    let interrupt = session.env.interrupt.clone();
    let mut interrupted: download::Interrupted<'_> = interrupt.wait();
    // Polled once at once, so that it listens from here on.
    let fetched = if download::fired(&mut interrupted).await {
        Fetched {
            interrupted: true,
            ..Fetched::default()
        }
    } else {
        fetch(session, case, &record, request, context, &mut interrupted).await?
    };
    // The local file names of an add, and of a review set's export, come
    // from the tenant's, so their JSON paths go under `localPath`, which
    // `--wrap-untrusted` wraps; other actions keep `path`.
    let path_key = if super::review_set_write::is_add(&record)
        || matches!(record.detail(), Some(OperationDetail::ReviewSetExport(_)))
    {
        "localPath"
    } else {
        "path"
    };
    finish(
        session,
        fetched.done,
        fetched.reasons,
        fetched.interrupted,
        path_key,
    )
}

/// What `fetch` wrote, and why the download is incomplete, if it is.
#[derive(Default)]
pub struct Fetched {
    pub done: Vec<Done>,
    /// Exit-4 reasons: the operation did not succeed, or a file cannot be
    /// downloaded.
    pub reasons: Vec<Value>,
    /// Each file found at its target that the server's refusal left
    /// unchecked (`Plan::Unverified`), as its position and the number of
    /// files to download.
    pub unverified: Vec<(usize, usize)>,
    /// Ctrl-C stopped it; the files already published are kept.
    pub interrupted: bool,
}

/// Downloads the files of `record`, a finished operation of `case` read
/// just before, as `request` asks, printing nothing but notices.
///
/// `interrupted` is the caller's Ctrl-C listener, kept for its whole run,
/// so that a Ctrl-C between two fetches, or after one, is not lost.
pub async fn fetch(
    session: &mut Session<'_>,
    case: CaseId,
    record: &crate::model::wire::OperationRecord,
    request: &Request,
    context: &Context,
    interrupted: &mut download::Interrupted<'_>,
) -> Result<Fetched> {
    let detail = record.detail();
    let export_detail = matches!(detail, Some(OperationDetail::SearchExport(_)));
    // An add's `size` is not its file's length (Observed, PR 10.2), so an
    // operation whose action and type disagree about being an add, or an
    // add whose type is missing or not recognised, cannot say how its
    // files are to be checked.
    let add_detail = matches!(detail, Some(OperationDetail::AddToReviewSet(_)));
    if add_detail != super::review_set_write::is_add(record) {
        return Err(PurviewError::FileNotDownloadable(MIXED_ADD.to_owned()));
    }
    // The manifest records the action alone, so a review set's export under
    // a search's action would be read later as that search's report.
    if matches!(detail, Some(OperationDetail::ReviewSetExport(_)))
        && record.action.as_deref() != Some(crate::model::wire::REVIEW_SET_EXPORT_ACTION)
    {
        return Err(PurviewError::FileNotDownloadable(
            MIXED_REVIEW_SET_EXPORT.to_owned(),
        ));
    }
    let files: Vec<FileRecord> = detail
        .as_ref()
        .map(|detail| detail.files().to_vec())
        .unwrap_or_default();
    if let Some(wanted) = &request.file {
        if !files
            .iter()
            .any(|file| file.file_name.as_deref() == Some(wanted.as_str()))
        {
            // The name is not repeated: it is tenant text.
            return Err(PurviewError::message(
                "the operation has no file with the name given to --file; 'purview operation \
                 get' lists its files",
            ));
        }
    }
    let mut reasons: Vec<Value> = Vec::new();
    if let Some(reason) = super::operation::incomplete_reason(
        record,
        super::operation::MessageAt::OperationGet {
            case,
            operation: &request.operation,
        },
    ) {
        let message = shown(session, reason["message"].as_str().unwrap_or_default());
        reasons.push(json!({"code": reason["code"], "message": message}));
    }
    // An add's file is checked against Content-Length and the size limits
    // alone.
    let size_is_length = !add_detail;
    let candidates = downloadable(
        context.client.rule(),
        &session.env.redactor,
        &files,
        Listing {
            wanted: request.file.as_deref(),
            keep: request.keep,
            size_is_length,
        },
        &mut reasons,
    );
    if candidates.is_empty() {
        if files.is_empty() {
            let _ = writeln!(
                session.env.stderr,
                "notice: operation {} lists no files",
                request.operation
            );
        }
        return Ok(Fetched {
            reasons,
            ..Fetched::default()
        });
    }
    // A known size over the limit is refused before anything is written.
    for (index, (file, _)) in candidates.iter().enumerate() {
        if let Some(size) = file.size.filter(|size| *size > context.limits.max_size) {
            return Err(PurviewError::message(format!(
                "a file of the operation is {size} bytes, over the {}-byte limit \
                 (config.json download.max_size); nothing was downloaded (file {} of those \
                 to download)",
                context.limits.max_size,
                index + 1
            )));
        }
    }
    // Every path the command prints is a full one (`docs/SPEC.md` section
    // 5.4), whatever --out or defaults.data_dir gave.
    let dir = match &request.out {
        Some(out) => {
            let dir = std::path::absolute(crate::config::normalise(out))?;
            prepare_dir(&dir)?;
            dir
        }
        None => {
            let root = match &context.data_root {
                Some(root) => root.clone(),
                None => crate::config::data_dir()?,
            };
            // Normalised first, as --out is, so a trailing separator
            // cannot make the link check follow a linked root.
            let root = std::path::absolute(crate::config::normalise(&root))?;
            prepare_dir(&root)?;
            let mut dir = root;
            for part in [
                "cases".to_owned(),
                case.to_string(),
                request.operation.to_string(),
            ] {
                dir.push(part);
                prepare_dir(&dir)?;
            }
            dir
        }
    };
    let _lock = DirLock::acquire(&dir, session.env.clock.as_ref()).await?;
    let mut manifest = Manifest::load(&dir)?;
    let action = record.action(Source::Single);
    // The command a 400 advises running again: only for an export's
    // detail, so that an action contradicted by the record's type names no
    // command, and only from the age at which refusals were seen (or an
    // unknown age) and never on the download that follows the submission,
    // so that a 400 on new files does not advise sending the write again.
    let may_have_expired = !request.just_submitted
        && record.created_date_time.is_none_or(|created| {
            session.env.clock.now().signed_duration_since(created) >= EXPIRY_MIN_AGE
        });
    let rerun = match action {
        Action::ExportReport if export_detail && may_have_expired => Some("purview report"),
        Action::ExportResult if export_detail && may_have_expired => Some("purview export create"),
        _ => None,
    };
    let action = action.label().to_owned();
    let ids = Ids {
        case,
        operation: request.operation.clone(),
        action,
    };
    let now = session.env.clock.now();
    let planner = Planner {
        dir: &dir,
        ids: &ids,
        overwrite: request.overwrite,
        limits: context.limits,
        of: candidates.len(),
        faults: &context.faults,
    };
    let mut plans = Vec::new();
    for (index, (file, name)) in candidates.into_iter().enumerate() {
        plans.push(planner.plan(&manifest, index + 1, file, name)?);
        // Planning reads every reused file whole; a Ctrl-C meanwhile stops
        // the run before the next file is planned or any request is made,
        // so a later file's refusal cannot hide it.
        if download::fired(interrupted).await {
            return Ok(stopped_with(plans, reasons, Vec::new()));
        }
    }
    // Files found with no entry that can be trusted are compared with a
    // fresh download first, so that a refusal comes before any new file is
    // published.
    let mut unsaved = false;
    let mut stopped = false;
    let mut unverified = Vec::new();
    for plan in &mut plans {
        let Plan::Compare {
            file,
            name,
            position,
        } = plan
        else {
            continue;
        };
        let target = Target {
            dir: &dir,
            name,
            position: *position,
            of: planner.of,
            rerun,
        };
        let compared = compare(session, context, file, &target, interrupted).await;
        let found = match compared {
            Ok(Some(found)) => found,
            Ok(None) => {
                stopped = true;
                break;
            }
            Err(error) if error.is_file_link_refused() => {
                // The server refused the comparison's download, as it does
                // once the links have expired: the file found cannot be
                // checked. It is kept, loses any entry that reaches it, and
                // the other files are still handled.
                let stale = owners(&dir, &manifest, name);
                if !stale.is_empty() {
                    manifest
                        .files
                        .retain(|entry| !stale.contains(&entry.file_name));
                    unsaved = true;
                }
                let reason = unverified_reason(&error, *position, planner.of);
                let _ = writeln!(
                    session.env.stderr,
                    "warning: {}",
                    reason["message"].as_str().unwrap_or_default()
                );
                reasons.push(reason);
                unverified.push((*position, planner.of));
                *plan = Plan::Unverified;
                continue;
            }
            Err(error) => {
                // A file shown to differ from the server's loses any entry
                // that reaches it, so that no reader takes it for this
                // file. The files already matched stay recorded, so that
                // the next run does not download them again. The refusal is
                // what the command reports, even if that write fails too.
                let mut dirty = unsaved;
                if error.metadata().0 == "TargetExists" {
                    let stale = owners(&dir, &manifest, name);
                    dirty |= !stale.is_empty();
                    manifest
                        .files
                        .retain(|entry| !stale.contains(&entry.file_name));
                }
                if dirty {
                    let _ = save_manifest(&manifest, &dir, session, context, Saving::Recovered);
                }
                return Err(error);
            }
        };
        manifest.record(entry(&ids, &found, &now, Recovery::Compared));
        unsaved = true;
        *plan = Plan::Done(found);
    }
    if unsaved {
        save_manifest(&manifest, &dir, session, context, Saving::Recovered)?;
    }
    if stopped {
        // Ctrl-C during a comparison: the files already verified or
        // recovered are listed, and nothing new was published.
        return Ok(stopped_with(plans, reasons, unverified));
    }
    let mut done = Vec::new();
    for plan in plans {
        let (file, name, replace, position) = match plan {
            Plan::Done(finished) => {
                done.push(finished);
                continue;
            }
            Plan::Unverified => continue,
            Plan::Compare { .. } => unreachable!("every comparison was made above"),
            Plan::Fetch {
                file,
                name,
                replace,
                position,
            } => (file, name, replace, position),
        };
        let placement = download::Placement {
            dir: &dir,
            name: &name,
            overwrite: replace,
        };
        let target = Target {
            dir: &dir,
            name: &name,
            position,
            of: planner.of,
            rerun,
        };
        let context_for = |error: PurviewError| target.located(error, "downloading");
        let staged = download::stage(
            &context.client,
            &file,
            &placement,
            context.limits,
            interrupted,
            &context.faults,
            &mut session.env.stderr,
        )
        .await
        .map_err(context_for)?;
        let Some(staged) = staged else {
            return Ok(Fetched {
                done,
                reasons,
                unverified,
                interrupted: true,
            });
        };
        let finished = Done {
            server_name: file.server_name.clone(),
            path: staged.target().to_path_buf(),
            bytes: staged.bytes,
            sha256: staged.sha256.clone(),
            declared_size: file.declared_size,
            position,
            of: planner.of,
            status: Status::Downloaded,
        };
        let recorded = entry(&ids, &finished, &session.env.clock.now(), Recovery::None);
        let saving = Saving::AfterPublishing {
            file: position,
            of: planner.of,
        };
        if replace {
            // Written ahead: the manifest no longer names the file being
            // replaced (under this name or another for the same file)
            // before the rename, so if the manifest cannot be written,
            // nothing is replaced. The replacement's entry is written only
            // after the rename, so if the rename fails, no entry describes
            // the old file as the new one: it has none, and the next run
            // compares it with the server's file.
            let replaced = owners(&dir, &manifest, &name);
            if !replaced.is_empty() {
                manifest
                    .files
                    .retain(|entry| !replaced.contains(&entry.file_name));
                save_manifest(&manifest, &dir, session, context, Saving::BeforeReplacing)?;
            }
        }
        staged
            .publish(replace, &context.faults, &mut session.env.stderr)
            .map_err(context_for)?;
        // A stale entry under another name for the same file, such as one
        // whose file was deleted by hand, goes too: at most one entry
        // reaches a file.
        let stale = owners(&dir, &manifest, &name);
        manifest
            .files
            .retain(|entry| !stale.contains(&entry.file_name));
        manifest.record(recorded);
        save_manifest(&manifest, &dir, session, context, saving)?;
        done.push(finished);
    }
    // A Ctrl-C after the last poll, such as during the hashing of files
    // that were all reused, is not lost.
    let interrupted = download::fired(interrupted).await;
    Ok(Fetched {
        done,
        reasons,
        unverified,
        interrupted,
    })
}

/// What a run stopped by Ctrl-C before any fetch gives: the files already
/// verified or recovered, and nothing new.
fn stopped_with(plans: Vec<Plan>, reasons: Vec<Value>, unverified: Vec<(usize, usize)>) -> Fetched {
    let done = plans
        .into_iter()
        .filter_map(|plan| match plan {
            Plan::Done(done) => Some(done),
            Plan::Fetch { .. } | Plan::Compare { .. } | Plan::Unverified => None,
        })
        .collect();
    Fetched {
        done,
        reasons,
        unverified,
        interrupted: true,
    }
}

/// The exit-4 reason for a file found at its target that the server's
/// refusal (`error`) left unchecked, by position. The code is the
/// refusal's, such as `DownloadLinkExpired`.
fn unverified_reason(error: &PurviewError, position: usize, of: usize) -> Value {
    json!({
        "code": error.metadata().0,
        "message": format!(
            "file {position} of {of} is already at its target but could not be checked against \
             the server ({error}); it is kept, with no entry in manifest.json, so no reader \
             takes it as this operation's file"
        ),
    })
}

/// Where one file goes, and how errors about it name it: by its position
/// among the files to download, never by its name, which is made from the
/// tenant's.
struct Target<'a> {
    dir: &'a Path,
    name: &'a str,
    position: usize,
    of: usize,
    /// The command a 400 advises running again, if any.
    rerun: Option<&'static str>,
}

impl Target<'_> {
    fn path(&self) -> PathBuf {
        self.dir.join(self.name)
    }

    fn exists(&self) -> PurviewError {
        PurviewError::TargetExists {
            file: self.position,
            of: self.of,
        }
    }

    /// `error` with the file's position, and a 400's advice set.
    fn located(&self, error: PurviewError, doing: &str) -> PurviewError {
        let error = match error {
            PurviewError::DownloadBadRequest { .. } => {
                PurviewError::DownloadBadRequest { rerun: self.rerun }
            }
            other => other,
        };
        error.context(format!("{doing} file {} of {}", self.position, self.of))
    }
}

/// Downloads `file` again into a temporary file and compares it with the
/// file already at the target, which no trusted entry reaches. The same
/// length and SHA-256 make it the server's file, recovered; anything else
/// is `TargetExists`, and the file found is never replaced. The temporary
/// file is removed either way. `Ok(None)` when Ctrl-C came first.
async fn compare(
    session: &mut Session<'_>,
    context: &Context,
    file: &DownloadableFile,
    target: &Target<'_>,
    interrupted: &mut download::Interrupted<'_>,
) -> Result<Option<Done>> {
    let placement = download::Placement {
        dir: target.dir,
        name: target.name,
        overwrite: false,
    };
    let staged = download::stage(
        &context.client,
        file,
        &placement,
        context.limits,
        interrupted,
        &context.faults,
        &mut session.env.stderr,
    )
    .await
    .map_err(|error| target.located(error, "checking against the server"))?;
    let Some(staged) = staged else {
        return Ok(None);
    };
    let path = target.path();
    // Read again: the file found must still be a regular file, not a link.
    let metadata = fs::symlink_metadata(&path)?;
    if crate::config::is_link_like(&metadata) || !metadata.is_file() {
        return Err(target.exists());
    }
    if let Some(hook) = &context.faults.before_compare_hash {
        hook(&path);
    }
    let (bytes, sha256) = digest_file(&path)?;
    if bytes != staged.bytes || sha256 != staged.sha256 {
        return Err(target.exists());
    }
    // A Ctrl-C during the hash of the file found ends the run here, before
    // it is recorded. The listener stays ready once fired.
    if download::fired(interrupted).await {
        return Ok(None);
    }
    Ok(Some(Done {
        server_name: file.server_name.clone(),
        path,
        bytes,
        sha256,
        declared_size: file.declared_size,
        position: target.position,
        of: target.of,
        status: Status::Recovered,
    }))
}

struct Ids {
    case: CaseId,
    operation: OperationId,
    action: String,
}

/// Why each file of `files` that `keep` allows could not be downloaded,
/// without fetching anything: the reasons `fetch` would give, by
/// position.
pub fn listing_reasons(
    rule: &download::DownloadRule,
    redactor: &crate::redact::Redactor,
    files: &[FileRecord],
    keep: Keep,
) -> Vec<Value> {
    let mut reasons = Vec::new();
    let listing = Listing {
        wanted: None,
        keep,
        size_is_length: true,
    };
    downloadable(rule, redactor, files, listing, &mut reasons);
    reasons
}

/// Which files `downloadable` keeps, and how it reads their sizes.
#[derive(Debug, Clone, Copy)]
struct Listing<'a> {
    /// A server file name, matched exactly.
    wanted: Option<&'a str>,
    keep: Keep,
    /// Whether Graph's `size` is the file's length; false for an add to a
    /// review set, whose `size` goes to `declared_size` instead.
    size_is_length: bool,
}

/// The files that can be downloaded, with their local names; a reason for
/// each that cannot. Names are made across every file of the operation,
/// so `--file` gives a file the same local name a full download does.
fn downloadable(
    rule: &download::DownloadRule,
    redactor: &crate::redact::Redactor,
    files: &[FileRecord],
    listing: Listing<'_>,
    reasons: &mut Vec<Value>,
) -> Vec<(DownloadableFile, String)> {
    let Listing {
        wanted,
        keep,
        size_is_length,
    } = listing;
    let named: Vec<&str> = files
        .iter()
        .filter_map(|file| file.file_name.as_deref())
        .filter(|name| !name.is_empty())
        .collect();
    let local = names::local_names(&named);
    let mut local = named.iter().zip(local);
    let mut kept = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let server_name = file.file_name.as_deref().filter(|name| !name.is_empty());
        let name = server_name.and_then(|_| local.next().and_then(|(_, name)| name));
        if wanted.is_some() && server_name != wanted {
            continue;
        }
        if server_name.is_some_and(|name| !keep.allows(name)) {
            continue;
        }
        let refuse = |reasons: &mut Vec<Value>, why: &str| {
            reasons.push(json!({
                "code": "FileNotDownloadable",
                "message": format!(
                    "file {} of the operation cannot be downloaded: {why}",
                    index + 1
                ),
            }));
        };
        let Some(server_name) = server_name else {
            refuse(reasons, "it has no fileName");
            continue;
        };
        // A name that holds a web address or a secret would carry it into
        // the local path and the manifest.
        if server_name.contains("://")
            || crate::redact::urls_in_text(server_name, redactor) != server_name
            || redactor.redact(server_name) != server_name
        {
            refuse(reasons, "its fileName holds a web address or a secret");
            continue;
        }
        let Some(name) = name else {
            refuse(
                reasons,
                "its fileName gives the same local name as another file's",
            );
            continue;
        };
        let Some(text) = file.download_url.as_deref() else {
            refuse(reasons, "it has no downloadUrl");
            continue;
        };
        let Ok(url) = Url::parse(text.trim()) else {
            refuse(reasons, "its downloadUrl is not a URL");
            continue;
        };
        match rule.origin(&url) {
            Ok(origin) => kept.push((
                DownloadableFile {
                    server_name: server_name.to_owned(),
                    url,
                    origin,
                    size: file.size.filter(|_| size_is_length),
                    declared_size: file.size.filter(|_| !size_is_length),
                    length_from_server: !size_is_length,
                },
                name,
            )),
            // The rule's reason names the check, never the URL.
            Err(why) => refuse(reasons, why),
        }
    }
    kept
}

/// Creates the directory privately when it is missing; an existing one
/// keeps its mode but must not be a link.
fn prepare_dir(dir: &Path) -> Result<()> {
    if crate::config::check_dir_kind(dir)?.is_none() {
        crate::config::ensure_private_dir(dir)?;
    }
    Ok(())
}

/// The manifest entry for the file at `dir/name`: one recorded under that
/// name, or under another name that reaches the same file, as `Report.zip`
/// and `report.zip` do on a case-insensitive file system.
pub(crate) fn entry_for<'m>(
    dir: &Path,
    manifest: &'m Manifest,
    name: &str,
    metadata: &fs::Metadata,
) -> Option<&'m Entry> {
    let path = dir.join(name);
    manifest.entry(name).or_else(|| {
        manifest
            .files
            .iter()
            .find(|entry| same_file(&path, metadata, &dir.join(&entry.file_name)))
    })
}

/// The local names of every manifest entry that reaches the file at
/// `dir/name`: the entry under that name, and any under another name for
/// the same file.
fn owners(dir: &Path, manifest: &Manifest, name: &str) -> Vec<String> {
    let path = dir.join(name);
    let target = fs::symlink_metadata(&path).ok();
    manifest
        .files
        .iter()
        .filter(|entry| {
            entry.file_name == name
                || target
                    .as_ref()
                    .is_some_and(|target| same_file(&path, target, &dir.join(&entry.file_name)))
        })
        .map(|entry| entry.file_name.clone())
        .collect()
}

/// Whether `other` is the same regular file as `path` (whose metadata,
/// read without following links, is `metadata`): the same device and
/// inode on Unix. Elsewhere, where the standard library gives no file
/// identity, the same canonical path, which Windows gives with the name's
/// stored case, so `Report.zip` and `report.zip` agree. A link is never the
/// same file.
pub(crate) fn same_file(path: &Path, metadata: &fs::Metadata, other: &Path) -> bool {
    let Ok(other_metadata) = fs::symlink_metadata(other) else {
        return false;
    };
    if !metadata.is_file()
        || !other_metadata.is_file()
        || crate::config::is_link_like(metadata)
        || crate::config::is_link_like(&other_metadata)
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = (path, other);
        metadata.dev() == other_metadata.dev() && metadata.ino() == other_metadata.ino()
    }
    #[cfg(not(unix))]
    {
        match (fs::canonicalize(path), fs::canonicalize(other)) {
            (Ok(first), Ok(second)) => first == second,
            _ => false,
        }
    }
}

/// What every file's plan shares.
struct Planner<'a> {
    dir: &'a Path,
    ids: &'a Ids,
    overwrite: bool,
    limits: Limits,
    /// How many files are to be downloaded, for the positions errors give.
    of: usize,
    faults: &'a DownloadFaults,
}

impl Planner<'_> {
    /// The plan for the file at `position` whose target is `dir/name`,
    /// made without any request. A file found there is reused only when
    /// an entry of this operation's file and action reaches it and still
    /// matches it; one that no such entry reaches is compared with a fresh
    /// download (`Plan::Compare`) unless a local check already shows it
    /// cannot be the server's file.
    fn plan(
        &self,
        manifest: &Manifest,
        position: usize,
        file: DownloadableFile,
        name: String,
    ) -> Result<Plan> {
        let path = self.dir.join(&name);
        let refused = |why: &str| {
            PurviewError::message(format!(
                "file {position} of the {} to download: its target {why}",
                self.of
            ))
        };
        let exists = || PurviewError::TargetExists {
            file: position,
            of: self.of,
        };
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Plan::Fetch {
                    file,
                    name,
                    replace: self.overwrite,
                    position,
                })
            }
            Err(error) => return Err(error.into()),
        };
        if crate::config::is_link_like(&metadata) {
            return Err(refused("is a link; refusing to write through it"));
        }
        if !metadata.is_file() {
            return Err(refused("exists and is not a regular file"));
        }
        if self.overwrite {
            return Ok(Plan::Fetch {
                file,
                name,
                replace: true,
                position,
            });
        }
        let entry = entry_for(self.dir, manifest, &name, &metadata);
        if let Some(entry) = entry {
            if !self.of_this_file(entry, &name, &file) {
                // Another file's entry: never taken over.
                return Err(exists());
            }
            if let Some(hook) = &self.faults.before_reuse_hash {
                hook(&path);
            }
            let (bytes, sha256) = digest_file(&path)?;
            if bytes != entry.size || sha256 != entry.sha256 {
                // Changed since it was recorded.
                return Err(exists());
            }
            if self.reusable(entry, &file) {
                return Ok(Plan::Done(Done {
                    declared_size: file.declared_size,
                    server_name: file.server_name,
                    path,
                    bytes,
                    sha256,
                    position,
                    of: self.of,
                    status: Status::AlreadyDownloaded,
                }));
            }
        }
        // Checks that need no request: a file over the cap its download
        // has, of another length than Graph gives, or that is not a zip
        // cannot be what a download would write.
        let cap = if file.length_from_server {
            self.limits.max_size
        } else {
            self.limits.cap(file.size)
        };
        let length = metadata.len();
        if length > cap || file.size.is_some_and(|size| size != length) || check_zip(&path).is_err()
        {
            return Err(exists());
        }
        Ok(Plan::Compare {
            file,
            name,
            position,
        })
    }

    /// Whether `entry` records this operation's `file` under `name`.
    fn of_this_file(&self, entry: &Entry, name: &str, file: &DownloadableFile) -> bool {
        entry.file_name == name
            && entry.case_id == self.ids.case.to_string()
            && entry.operation_id == self.ids.operation.to_string()
            && entry.server_file_name == file.server_name
    }

    /// Whether an entry of this file that matches the file on disk may be
    /// trusted without a request: of this operation's action, of the
    /// length Graph gives now (when it gives one that is the length), and
    /// not a recovery that an earlier release made without comparing.
    fn reusable(&self, entry: &Entry, file: &DownloadableFile) -> bool {
        entry.action == self.ids.action
            && file.size.is_none_or(|size| size == entry.size)
            && (!entry.recovered || entry.compared)
    }
}

/// How a file came to be recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recovery {
    /// Downloaded by the run that records it.
    None,
    /// Found at the target and byte for byte the same as a fresh download.
    Compared,
}

fn entry(ids: &Ids, done: &Done, now: &chrono::DateTime<chrono::Utc>, how: Recovery) -> Entry {
    let recovered = how == Recovery::Compared;
    Entry {
        case_id: ids.case.to_string(),
        operation_id: ids.operation.to_string(),
        action: ids.action.clone(),
        server_file_name: done.server_name.clone(),
        file_name: done
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        size: done.bytes,
        sha256: done.sha256.clone(),
        downloaded_at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        recovered,
        compared: recovered,
        extra: Default::default(),
    }
}

/// Why the manifest is being saved, for the error if it cannot be.
#[derive(Debug, Clone, Copy)]
enum Saving {
    Recovered,
    BeforeReplacing,
    /// After the file at this position was published.
    AfterPublishing {
        file: usize,
        of: usize,
    },
}

/// Saves the manifest. After a publication, a failure is
/// `ManifestWriteFailed`, naming the file that stays by its position.
fn save_manifest(
    manifest: &Manifest,
    dir: &Path,
    session: &Session<'_>,
    context: &Context,
    saving: Saving,
) -> Result<()> {
    let saved = if context.faults.manifest_write {
        Err(PurviewError::message("the manifest write was made to fail"))
    } else {
        manifest.save(dir, &session.env.redactor)
    };
    let Err(error) = saved else {
        return Ok(());
    };
    Err(match saving {
        Saving::AfterPublishing { file, of } => PurviewError::ManifestWriteFailed {
            file,
            of,
            reason: sanitize(&error.to_string()),
        },
        Saving::Recovered => error.context("recording recovered files in manifest.json"),
        Saving::BeforeReplacing => error
            .context("updating manifest.json before replacing the file, so nothing was replaced"),
    })
}

/// What an interrupted run says. The temporary file of the file in flight
/// is removed; the files already published stay recorded.
const INTERRUPTED: &str = "interrupted; the files listed were written and recorded, and running \
                           the same command again downloads the rest";

/// Prints what was done: every path (under `path_key` in JSON), and the
/// reasons for exit 4, or exit 130 when Ctrl-C ended the run.
fn finish(
    session: &mut Session<'_>,
    done: Vec<Done>,
    reasons: Vec<Value>,
    interrupted: bool,
    path_key: &str,
) -> Result<Produced> {
    let exit_code = if interrupted {
        130
    } else if reasons.is_empty() {
        0
    } else {
        4
    };
    if session.output.format == OutputFormat::Json {
        let count = done.len();
        let results: Vec<Value> = done
            .iter()
            .map(|done| {
                let mut entry = json!({
                    "fileName": done.server_name,
                    "size": done.bytes,
                    "sha256": done.sha256,
                    "status": done.status.as_str(),
                });
                entry[path_key] = json!(done.path.to_string_lossy());
                if let Some(declared) = done.declared_size {
                    entry["declaredSize"] = json!(declared);
                }
                entry
            })
            .collect();
        let declared = done.iter().any(|done| done.declared_size.is_some());
        let mut output = session.output.clone();
        if exit_code != 0 {
            // Exit 4 prints the whole envelope, so that the outcome has
            // somewhere to go.
            output.results_only = false;
        }
        let mut document =
            output.untrusted_json_value(Value::Array(results), count, &session.env.redactor)?;
        if let Value::Object(object) = &mut document {
            if declared {
                object.insert("notes".into(), json!([DECLARED_SIZE_NOTE]));
            }
            if !reasons.is_empty() {
                object.insert(
                    "outcome".into(),
                    json!({"code": "Incomplete", "reasons": reasons}),
                );
            }
            if interrupted {
                object.insert(
                    "error".into(),
                    json!({"code": "Interrupted", "status": 0, "message": INTERRUPTED}),
                );
            }
        }
        return Ok(Produced {
            exit_code,
            document: Some(document),
        });
    }
    let rows: Vec<Vec<String>> = done
        .iter()
        .map(|done| {
            vec![
                done.status.as_str().to_owned(),
                done.bytes.to_string(),
                done.path.display().to_string(),
            ]
        })
        .collect();
    write_rows(&mut session.env.stdout, session.output, COLUMNS, &rows)?;
    if done.iter().any(|done| done.declared_size.is_some()) {
        let _ = writeln!(session.env.stderr, "notice: {DECLARED_SIZE_NOTE}");
    }
    for reason in &reasons {
        let _ = writeln!(
            session.env.stderr,
            "incomplete: {}",
            sanitize(reason["message"].as_str().unwrap_or_default())
        );
    }
    if interrupted {
        let _ = writeln!(session.env.stderr, "{INTERRUPTED}");
    }
    Ok(Produced {
        exit_code,
        document: None,
    })
}
