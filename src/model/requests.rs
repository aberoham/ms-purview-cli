//! Request bodies (`docs/SPEC.md` section 7.5). Each write's body is one of
//! these types, so that what a command can send is fixed by the type: a
//! search's data source scope can only be every tenant mailbox, and an
//! added source only a mailbox or a site.

use serde::{Serialize, Serializer};

/// Serialises only as `"allTenantMailboxes"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllTenantMailboxes;

impl Serialize for AllTenantMailboxes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("allTenantMailboxes")
    }
}

/// `POST /security/cases/ediscoveryCases`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCase<'a> {
    pub display_name: &'a str,
    pub description: &'a str,
}

/// `POST /security/cases/ediscoveryCases/{case}/searches`. It has no field
/// for custodians, non-custodial sources or any other scope.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSearch<'a> {
    pub display_name: &'a str,
    pub description: &'a str,
    pub content_query: &'a str,
    pub data_source_scopes: AllTenantMailboxes,
}

/// `POST …/searches/{search}/additionalSources` (`docs/SPEC.md` section
/// 7.5): one person's mailbox, or one site by its URL. These two are the
/// only source types in the crate; a person's OneDrive is a site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdditionalSource<'a> {
    /// `{"@odata.type": "microsoft.graph.security.userSource", "email",
    /// "includedSources": "mailbox"}`: the mailbox only (Observed, PR 7.0).
    Mailbox { email: &'a str },
    /// `{"@odata.type": "microsoft.graph.security.siteSource", "site":
    /// {"webUrl"}}` (Observed, PR 7.0).
    Site { web_url: &'a str },
}

impl Serialize for AdditionalSource<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Mailbox { email } => {
                map.serialize_entry("@odata.type", "microsoft.graph.security.userSource")?;
                map.serialize_entry("email", email)?;
                map.serialize_entry("includedSources", "mailbox")?;
            }
            Self::Site { web_url } => {
                map.serialize_entry("@odata.type", "microsoft.graph.security.siteSource")?;
                map.serialize_entry("site", &serde_json::json!({ "webUrl": web_url }))?;
            }
        }
        map.end()
    }
}

/// `POST …/{case}/legalHolds` (`docs/SPEC.md` section 7.5). Without a
/// query the hold keeps all content in its sources and `contentQuery` is
/// left out of the body (Docs); with one it keeps what the query matches.
/// It has no field for sources: each is added by its own request.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateHold<'a> {
    pub display_name: &'a str,
    pub description: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_query: Option<&'a str>,
}

/// One source of a hold, as the "Create userSource" and "Create
/// siteSource" examples send it (Docs): `{"email", "includedSources":
/// "mailbox"}` (Observed, PR 8.0a) or `{"site": {"webUrl"}}` (Not checked
/// until PR 8.0b), with no `@odata.type`. A team's group mailbox is a
/// `Mailbox` with the group's mail; a OneDrive is a `Site` with its URL. A
/// separate type from `AdditionalSource`, so a search's source body cannot
/// be sent to a hold or the reverse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldSource<'a> {
    Mailbox { email: &'a str },
    Site { web_url: &'a str },
}

/// How a hold's site source gives its URL. "Create siteSource" types
/// `site` as a String holding the URL in its parameter table, and sends
/// `{"site": {"webUrl": …}}` in its example (Docs); the tool sends the
/// example's object, the shape Graph accepted for a search's site source
/// (Observed, PR 7.0). Which a hold accepts is PR 8.0b's question; should
/// it be the String, this one constant changes, together with its unit
/// test, and `site` then needs a place in `output::UNTRUSTED_KEYS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteForm {
    /// `{"site": {"webUrl": "<url>"}}`.
    Object,
    /// `{"site": "<url>"}`.
    #[allow(dead_code)]
    Text,
}

/// The form `HoldSource::Site` is sent in (Assumption until PR 8.0b).
pub const HOLD_SITE_FORM: SiteForm = SiteForm::Object;

impl HoldSource<'_> {
    fn serialize_with<S: Serializer>(
        &self,
        serializer: S,
        form: SiteForm,
    ) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            Self::Mailbox { email } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("email", email)?;
                map.serialize_entry("includedSources", "mailbox")?;
                map.end()
            }
            Self::Site { web_url } => {
                let mut map = serializer.serialize_map(Some(1))?;
                match form {
                    SiteForm::Object => {
                        map.serialize_entry("site", &serde_json::json!({ "webUrl": web_url }))?
                    }
                    SiteForm::Text => map.serialize_entry("site", web_url)?,
                }
                map.end()
            }
        }
    }
}

impl Serialize for HoldSource<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.serialize_with(serializer, HOLD_SITE_FORM)
    }
}

/// `POST …/{case}/reviewSets` (`docs/SPEC.md` section 3.5): the review
/// set's name and description, nothing else (Docs).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateReviewSet<'a> {
    pub display_name: &'a str,
    pub description: &'a str,
}

/// The search an add copies from: `{"id": <search id>}`. That Graph takes
/// the search as an object holding its id follows the parameter's type
/// (Docs); the exact shape is an Assumption until PR 10.2's acceptance
/// check.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct SearchReference {
    pub id: crate::routes::SearchId,
}

impl Serialize for crate::routes::SearchId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// `itemsToInclude` of an add: the search's hits, and with
/// `--include-partially-indexed` its partially indexed items too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemsToInclude {
    /// `searchHits`.
    SearchHits,
    /// `searchHits,partiallyIndexed` (Observed, PR 10.0: an add with it
    /// succeeded).
    WithPartiallyIndexed,
}

impl ItemsToInclude {
    /// The value as sent.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SearchHits => "searchHits",
            Self::WithPartiallyIndexed => "searchHits,partiallyIndexed",
        }
    }
}

impl Serialize for ItemsToInclude {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// `additionalDataOptions` of an add under `--teams-context`. That it is
/// the review set's form of an export's Teams context is an Assumption
/// until PR 10.2's acceptance check (`docs/SPEC.md` section 3.5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConversationExpansion;

impl ConversationExpansion {
    pub const VALUE: &'static str = "messageConversationExpansion";
}

impl Serialize for ConversationExpansion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(Self::VALUE)
    }
}

/// `POST …/reviewSets/{set}/addToReviewSet` (`docs/SPEC.md` section 3.5):
/// the search, the items to include and, under `--teams-context`, the
/// conversation expansion. No other option is sent.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddToReviewSet {
    pub search: SearchReference,
    pub items_to_include: ItemsToInclude,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_data_options: Option<ConversationExpansion>,
}

/// `exportOptions` of a review set's export: the original files, with the
/// summary and load files Graph always includes (Docs). It serialises only
/// as `originalFiles`. That Graph accepts it alone is an Assumption: the
/// two exports observed in PR 10.0 sent `originalFiles,fileInfo`
/// (`docs/api-notes.md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OriginalFiles;

impl OriginalFiles {
    pub const VALUE: &'static str = "originalFiles";
}

impl Serialize for OriginalFiles {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(Self::VALUE)
    }
}

/// `POST …/reviewSets/{set}/export` (`docs/SPEC.md` section 3.5): the
/// export's name and description, the original files, and the structure,
/// `msg` or `pst` (`none` and the deprecated `directory` are never sent).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportReviewSet<'a> {
    pub output_name: &'a str,
    pub description: &'a str,
    pub export_options: OriginalFiles,
    pub export_structure: ExportFormat,
}

/// `POST …/searches/{search}/estimateStatistics`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EstimateRequest {
    /// Always `includeQueryStats`.
    pub statistics_options: IncludeQueryStats,
}

/// Serialises only as `"includeQueryStats"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IncludeQueryStats;

impl Serialize for IncludeQueryStats {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("includeQueryStats")
    }
}

/// `POST …/searches/{search}/exportReport` (`docs/SPEC.md` section 7.5):
/// every hit, from the locations with hits.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportReportRequest<'a> {
    pub display_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<&'a str>,
    pub export_criteria: SearchHits,
    pub export_location: ResponsiveLocations,
    /// `Some` by default; `None` under `--no-teams-context`, a body Graph
    /// accepted (Observed, PR 2.5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_options: Option<TeamsConversations>,
}

/// Serialises only as `"searchHits"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchHits;

impl Serialize for SearchHits {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("searchHits")
    }
}

/// Serialises only as `"responsiveLocations"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResponsiveLocations;

impl ResponsiveLocations {
    pub const VALUE: &'static str = "responsiveLocations";
}

impl Serialize for ResponsiveLocations {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(Self::VALUE)
    }
}

/// Serialises only as `"teamsAndYammerConversations"`: the conversation
/// around each Teams hit (`docs/SPEC.md` section 6.6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TeamsConversations;

impl Serialize for TeamsConversations {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("teamsAndYammerConversations")
    }
}

/// `POST …/searches/{search}/exportResult` (`docs/SPEC.md` section 7.5):
/// every hit, from the locations with hits, as `.msg` files (or, with
/// `--format pst`, `.pst` files) with the item report beside them.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResultRequest<'a> {
    pub display_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<&'a str>,
    /// `exportCriteria` and `additionalOptions`, from one value so that
    /// `advancedIndexing` is never sent without `partiallyIndexed`.
    #[serde(flatten)]
    pub options: ExportOptions,
    pub export_location: ResponsiveLocations,
    pub export_format: ExportFormat,
}

/// Whether an export includes the search's partially indexed items
/// (`--include-partially-indexed`), and with them advanced indexing
/// (`--advanced-indexing`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PartiallyIndexed {
    /// `exportCriteria: searchHits`.
    #[default]
    Excluded,
    /// `exportCriteria: searchHits,partiallyIndexed` (Docs).
    Included,
    /// `searchHits,partiallyIndexed`, and `advancedIndexing` added to
    /// `additionalOptions`, which needs `partiallyIndexed` (Docs).
    WithAdvancedIndexing,
}

impl PartiallyIndexed {
    /// Whether partially indexed items are asked for.
    pub fn included(self) -> bool {
        self != Self::Excluded
    }
}

/// The further `additionalOptions` of an export, each asked for by a flag of
/// `export create`; any of them may go with any other (Docs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportExtras {
    /// `--html-transcripts`.
    pub html_transcripts: bool,
    /// `--cloud-attachments`.
    pub cloud_attachments: bool,
    /// `--folder-paths`.
    pub folder_paths: bool,
    /// `--condense-paths`.
    pub condense_paths: bool,
    /// `--friendly-names`.
    pub friendly_names: bool,
    /// `--split-by-location`.
    pub split_by_location: bool,
}

impl ExportExtras {
    /// The values asked for, as sent.
    pub fn values(self) -> Vec<&'static str> {
        [
            (self.html_transcripts, "htmlTranscripts"),
            (self.cloud_attachments, "cloudAttachments"),
            (self.folder_paths, "includeFolderAndPath"),
            (self.condense_paths, "condensePaths"),
            (self.friendly_names, "friendlyName"),
            (self.split_by_location, "splitSource"),
        ]
        .into_iter()
        .filter_map(|(asked, value)| asked.then_some(value))
        .collect()
    }

    pub fn any(self) -> bool {
        self != Self::default()
    }
}

/// An export's `exportCriteria` and `additionalOptions`: the search's hits,
/// with its partially indexed items when asked; the report always, the
/// conversation around each Teams hit unless `--no-teams-context`, and
/// advanced indexing and the further options when asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportOptions {
    pub teams_context: bool,
    pub partially_indexed: PartiallyIndexed,
    pub extras: ExportExtras,
}

impl ExportOptions {
    /// `exportCriteria` as sent.
    pub fn criteria(self) -> &'static str {
        if self.partially_indexed.included() {
            "searchHits,partiallyIndexed"
        } else {
            "searchHits"
        }
    }

    /// `additionalOptions` as sent: `teamsAndYammerConversations,
    /// includeReport` (Observed) or `includeReport` (Observed, in field use
    /// of v0.7.1), then `,advancedIndexing` under `--advanced-indexing` and
    /// the further options asked for.
    pub fn additional(self) -> String {
        let mut options = String::from(if self.teams_context {
            "teamsAndYammerConversations,includeReport"
        } else {
            "includeReport"
        });
        if self.partially_indexed == PartiallyIndexed::WithAdvancedIndexing {
            options.push_str(",advancedIndexing");
        }
        for value in self.extras.values() {
            options.push(',');
            options.push_str(value);
        }
        options
    }
}

impl Serialize for ExportOptions {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("exportCriteria", self.criteria())?;
        map.serialize_entry("additionalOptions", &self.additional())?;
        map.end()
    }
}

/// An export's `exportFormat`: `msg`, the format `export read` reads, or
/// `pst`, one or more `.pst` files per mailbox (Docs). It serialises only
/// as one of the two; `eml`, which the documentation calls deprecated, is
/// never sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExportFormat {
    #[default]
    Msg,
    Pst,
}

impl ExportFormat {
    /// The value sent, also shown in the plan.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Msg => "msg",
            Self::Pst => "pst",
        }
    }
}

impl Serialize for ExportFormat {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_hold_and_its_source_serialise_as_documented() {
        let hold = serde_json::to_value(super::CreateHold {
            display_name: "h",
            description: "d",
            content_query: None,
        })
        .unwrap();
        assert_eq!(
            hold,
            serde_json::json!({"displayName": "h", "description": "d"})
        );
        let hold = serde_json::to_value(super::CreateHold {
            display_name: "h",
            description: "d",
            content_query: Some("sent>=2025-01-01"),
        })
        .unwrap();
        assert_eq!(hold["contentQuery"], "sent>=2025-01-01");
        let source = serde_json::to_value(super::HoldSource::Mailbox {
            email: "alex@contoso.example",
        })
        .unwrap();
        assert_eq!(
            source,
            serde_json::json!({"email": "alex@contoso.example", "includedSources": "mailbox"})
        );
    }

    /// A hold's site source is sent as the "Create siteSource" example
    /// sends it, and the String form of its parameter table is one
    /// constant away.
    #[test]
    fn a_hold_site_source_serialises_in_the_chosen_form() {
        let site = super::HoldSource::Site {
            web_url: "https://contoso.sharepoint.example/sites/orders",
        };
        assert_eq!(super::HOLD_SITE_FORM, super::SiteForm::Object);
        assert_eq!(
            serde_json::to_value(&site).unwrap(),
            serde_json::json!({"site": {"webUrl": "https://contoso.sharepoint.example/sites/orders"}})
        );
        let text = site
            .serialize_with(serde_json::value::Serializer, super::SiteForm::Text)
            .unwrap();
        assert_eq!(
            text,
            serde_json::json!({"site": "https://contoso.sharepoint.example/sites/orders"})
        );
    }

    #[test]
    fn a_source_serialises_as_one_of_two_shapes() {
        let mailbox = serde_json::to_value(super::AdditionalSource::Mailbox {
            email: "alex@contoso.example",
        })
        .unwrap();
        assert_eq!(
            mailbox,
            serde_json::json!({
                "@odata.type": "microsoft.graph.security.userSource",
                "email": "alex@contoso.example",
                "includedSources": "mailbox"
            })
        );
        let site = serde_json::to_value(super::AdditionalSource::Site {
            web_url: "https://contoso.sharepoint.example/sites/a",
        })
        .unwrap();
        assert_eq!(
            site,
            serde_json::json!({
                "@odata.type": "microsoft.graph.security.siteSource",
                "site": {"webUrl": "https://contoso.sharepoint.example/sites/a"}
            })
        );
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn an_export_body_is_the_observed_one_and_always_asks_for_the_report() {
        let body = serde_json::to_value(ExportResultRequest {
            display_name: "export 2026-03-14 0930Z",
            description: None,
            options: ExportOptions {
                teams_context: true,
                partially_indexed: PartiallyIndexed::Excluded,
                extras: ExportExtras::default(),
            },
            export_location: ResponsiveLocations,
            export_format: ExportFormat::Msg,
        })
        .unwrap();
        assert_eq!(
            body,
            json!({
                "displayName": "export 2026-03-14 0930Z",
                "exportCriteria": "searchHits",
                "exportLocation": "responsiveLocations",
                "additionalOptions": "teamsAndYammerConversations,includeReport",
                "exportFormat": "msg",
            })
        );
        let body = serde_json::to_value(ExportResultRequest {
            display_name: "n",
            description: Some("why"),
            options: ExportOptions {
                teams_context: false,
                partially_indexed: PartiallyIndexed::Excluded,
                extras: ExportExtras::default(),
            },
            export_location: ResponsiveLocations,
            export_format: ExportFormat::Msg,
        })
        .unwrap();
        assert_eq!(body["additionalOptions"], "includeReport");
        assert_eq!(body["description"], "why");
    }

    #[test]
    fn an_export_body_asks_for_pst_only_when_told_to() {
        let body = |format| {
            serde_json::to_value(ExportResultRequest {
                display_name: "n",
                description: None,
                options: ExportOptions {
                    teams_context: false,
                    partially_indexed: PartiallyIndexed::Excluded,
                    extras: ExportExtras::default(),
                },
                export_location: ResponsiveLocations,
                export_format: format,
            })
            .unwrap()
        };
        assert_eq!(ExportFormat::default(), ExportFormat::Msg);
        assert_eq!(body(ExportFormat::default())["exportFormat"], "msg");
        let pst = body(ExportFormat::Pst);
        assert_eq!(
            pst,
            json!({
                "displayName": "n",
                "exportCriteria": "searchHits",
                "exportLocation": "responsiveLocations",
                "additionalOptions": "includeReport",
                "exportFormat": "pst",
            })
        );
    }

    #[test]
    fn partially_indexed_items_and_advanced_indexing_change_only_their_two_values() {
        let body = |teams_context, partially_indexed| {
            serde_json::to_string(&ExportResultRequest {
                display_name: "n",
                description: None,
                options: ExportOptions {
                    teams_context,
                    partially_indexed,
                    extras: ExportExtras::default(),
                },
                export_location: ResponsiveLocations,
                export_format: ExportFormat::Msg,
            })
            .unwrap()
        };
        // Without the flags, the same keys and values as before them. The
        // struct puts `additionalOptions` before `exportLocation`; the plan
        // sends the body through `serde_json::to_value`, which sorts the
        // keys, so the bytes sent are unchanged (tests/exports.rs).
        assert_eq!(
            body(true, PartiallyIndexed::Excluded),
            "{\"displayName\":\"n\",\"exportCriteria\":\"searchHits\",\
             \"additionalOptions\":\"teamsAndYammerConversations,includeReport\",\
             \"exportLocation\":\"responsiveLocations\",\"exportFormat\":\"msg\"}"
        );
        let value = |teams_context, partially_indexed| -> serde_json::Value {
            serde_json::from_str(&body(teams_context, partially_indexed)).unwrap()
        };
        let included = value(true, PartiallyIndexed::Included);
        assert_eq!(included["exportCriteria"], "searchHits,partiallyIndexed");
        assert_eq!(
            included["additionalOptions"],
            "teamsAndYammerConversations,includeReport"
        );
        let advanced = value(false, PartiallyIndexed::WithAdvancedIndexing);
        assert_eq!(advanced["exportCriteria"], "searchHits,partiallyIndexed");
        assert_eq!(
            advanced["additionalOptions"],
            "includeReport,advancedIndexing"
        );
        assert_eq!(
            value(true, PartiallyIndexed::WithAdvancedIndexing)["additionalOptions"],
            "teamsAndYammerConversations,includeReport,advancedIndexing"
        );
        assert_eq!(advanced.as_object().unwrap().len(), 5);
    }

    #[test]
    fn each_further_option_adds_its_own_value() {
        let every = ExportExtras {
            html_transcripts: true,
            cloud_attachments: true,
            folder_paths: true,
            condense_paths: true,
            friendly_names: true,
            split_by_location: true,
        };
        let options = |extras| ExportOptions {
            teams_context: false,
            partially_indexed: PartiallyIndexed::Excluded,
            extras,
        };
        assert_eq!(
            options(every).additional(),
            "includeReport,htmlTranscripts,cloudAttachments,includeFolderAndPath,condensePaths,\
             friendlyName,splitSource"
        );
        assert!(!ExportExtras::default().any());
        let one = ExportExtras {
            friendly_names: true,
            ..ExportExtras::default()
        };
        assert!(one.any());
        assert_eq!(options(one).additional(), "includeReport,friendlyName");
        assert_eq!(options(one).criteria(), "searchHits");
    }

    #[test]
    fn a_search_body_always_scopes_every_tenant_mailbox() {
        let body = serde_json::to_value(CreateSearch {
            display_name: "n",
            description: "d",
            content_query: "\"orders-api\"",
            data_source_scopes: AllTenantMailboxes,
        })
        .unwrap();
        assert_eq!(
            body,
            json!({
                "displayName": "n",
                "description": "d",
                "contentQuery": "\"orders-api\"",
                "dataSourceScopes": "allTenantMailboxes",
            })
        );
    }

    #[test]
    fn an_estimate_body_asks_for_query_statistics() {
        let body = serde_json::to_value(EstimateRequest {
            statistics_options: IncludeQueryStats,
        })
        .unwrap();
        assert_eq!(body, json!({"statisticsOptions": "includeQueryStats"}));
    }

    #[test]
    fn a_case_body_has_the_name_and_description_only() {
        let body = serde_json::to_value(CreateCase {
            display_name: "n",
            description: "d",
        })
        .unwrap();
        assert_eq!(body, json!({"displayName": "n", "description": "d"}));
    }

    #[test]
    fn a_report_body_is_the_observed_one_and_drops_only_what_is_absent() {
        let body = serde_json::to_value(ExportReportRequest {
            display_name: "report 2026-03-14 0930Z",
            description: None,
            export_criteria: SearchHits,
            export_location: ResponsiveLocations,
            additional_options: Some(TeamsConversations),
        })
        .unwrap();
        assert_eq!(
            body,
            json!({
                "displayName": "report 2026-03-14 0930Z",
                "exportCriteria": "searchHits",
                "exportLocation": "responsiveLocations",
                "additionalOptions": "teamsAndYammerConversations",
            })
        );
        let body = serde_json::to_value(ExportReportRequest {
            display_name: "n",
            description: Some("why"),
            export_criteria: SearchHits,
            export_location: ResponsiveLocations,
            additional_options: None,
        })
        .unwrap();
        assert_eq!(
            body,
            json!({
                "displayName": "n",
                "description": "why",
                "exportCriteria": "searchHits",
                "exportLocation": "responsiveLocations",
            })
        );
    }
}
