//! Typed async HTTP client for `rain-server`.

use rain_core::{
    ActivityEntry, ActivitySource, AttachmentInfo, AttachmentPath, Block, CalendarSource,
    CellRange, CellRef, CreateSpreadsheetResponse, DailyNotesPreferences, EditBatch,
    EditSpreadsheetResponse, ExportFormat, ExportOptions, ExportReport, ExportedSpreadsheet,
    FolderPath, FolderSummary, Frontmatter, GitCommitResult, GitStatus, GitSyncResult,
    MarkdownImportOptions, MarkdownImportPlan, MarkdownImportResult, Page, PageHistoryDiff,
    PagePath, PageQuery, PageQueryRow, PageRevision, PageSnapshotSummary, PageSummary,
    RestoreOutcome, SavedView, SearchHit, SpreadsheetCells, SpreadsheetOverview, SpreadsheetPath,
    SpreadsheetStats, SpreadsheetSummary, TagSummary, TemplatePreferences, TodoFilter, TodoItem,
    TrashItem, VaultGraph,
};
use reqwest::{Client, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use crate::error::ClientError;
use crate::pairing::parse_pairing_uri;
use crate::types::{
    ActivityListEnvelope, AddTodoBody, AddTodoResult, AppendBlocksBody, AppendMarkdownBody,
    ApplyTemplateBody, AttachmentListEnvelope, BacklinksBundle, CalendarEventsBundle,
    CalendarSourcesEnvelope, CalendarStatusBundle, ClipUrlBody, ConflictEnvelope,
    CreateEventNoteBody, CreateFolderBody, CreatePageBody, CreateSpreadsheetBody,
    DailyNoteResponse, DeleteViewEnvelope, DeviceInfo, DeviceListEnvelope, EmptyTrashEnvelope,
    ErrorEnvelope, FolderListEnvelope, GitCommitBody, HealthInfo, ImportSpreadsheetBody,
    MarkdownImportBody, OpenDailyNoteBody, PageHistoryEnvelope, PageListEnvelope, PairClaimBody,
    PairClaimInfo, PairStartBody, PairStartInfo, QueryResponseEnvelope, RenameFolderBody,
    RenamePageBody, RenameSpreadsheetBody, RestoreTrashBody, ResultChangeEnvelope, SearchEnvelope,
    SearchResults, SetPagePropertyBody, SpreadsheetConflictEnvelope, SpreadsheetListEnvelope,
    TagListEnvelope, TemplatesBundle, TodoListEnvelope, ToggleTodoBody, TrashListEnvelope,
    UpdateBlocksBody, UpdateCalendarPreferencesBody, UpdateDailyPreferencesBody,
    UpdateFolderMetaBody, UpdateMarkdownBody, VaultInfo, ViewListEnvelope,
};
use crate::ws::EventSubscription;

/// Platform-agnostic thin typed client for `rain-server`.
#[derive(Clone, Debug)]
pub struct RainClient {
    http: Client,
    base_url: String,
    token: String,
    source: ActivitySource,
}

fn http_client_for_source(source: ActivitySource) -> Client {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Ok(value) = reqwest::header::HeaderValue::from_str(source.as_str()) {
        headers.insert(
            reqwest::header::HeaderName::from_static("x-rain-source"),
            value,
        );
    }
    Client::builder()
        .default_headers(headers)
        .build()
        .unwrap_or_else(|_| Client::new())
}

impl RainClient {
    /// Creates a new [`RainClient`] targeting `base_url` with bearer `token`.
    #[must_use]
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        let source = ActivitySource::App;
        Self {
            http: http_client_for_source(source),
            base_url,
            token: token.into(),
            source,
        }
    }

    /// Returns a client that tags requests with `X-Rain-Source: <source>`.
    #[must_use]
    pub fn with_source(mut self, source: ActivitySource) -> Self {
        self.source = source;
        self.http = http_client_for_source(source);
        self
    }

    /// Returns the activity source sent with each request.
    #[must_use]
    pub fn source(&self) -> ActivitySource {
        self.source
    }

    /// Returns the server base HTTP URL.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Returns the bearer token used for requests.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Claims a `rain://pair?url=...&code=...` URI and returns `(RainClient, PairClaimInfo)`.
    pub async fn pair_claim(
        uri: &str,
        device_name: impl Into<String>,
    ) -> Result<(Self, PairClaimInfo), ClientError> {
        let parsed = parse_pairing_uri(uri)?;
        let info = Self::pair_claim_raw(&parsed.server_url, &parsed.code, device_name).await?;
        let client = Self::new(&info.server_url, &info.token);
        Ok((client, info))
    }

    /// Claims a single-use pairing code directly against `server_url`.
    pub async fn pair_claim_raw(
        server_url: &str,
        code: &str,
        device_name: impl Into<String>,
    ) -> Result<PairClaimInfo, ClientError> {
        let http = Client::new();
        let url = format!("{}/v1/pair/claim", server_url.trim_end_matches('/'));
        let name = device_name.into();
        let resp = http
            .post(url)
            .json(&PairClaimBody {
                code,
                device_name: &name,
            })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `GET /v1/health`
    pub async fn health(&self) -> Result<HealthInfo, ClientError> {
        let url = format!("{}/v1/health", self.base_url);
        let resp = self.http.get(url).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/vault`
    pub async fn vault_info(&self) -> Result<VaultInfo, ClientError> {
        let url = format!("{}/v1/vault", self.base_url);
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/attachments`
    pub async fn list_attachments(&self) -> Result<Vec<AttachmentInfo>, ClientError> {
        let url = self.endpoint(&["v1", "attachments"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: AttachmentListEnvelope = decode_response(resp).await?;
        Ok(env.attachments)
    }

    /// `POST /v1/attachments?name=<file_name>` uploading raw attachment bytes.
    pub async fn upload_attachment(
        &self,
        file_name: &str,
        bytes: Vec<u8>,
    ) -> Result<AttachmentInfo, ClientError> {
        let mut url = self.endpoint(&["v1", "attachments"])?;
        url.query_pairs_mut().append_pair("name", file_name);
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(bytes)
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `GET /v1/attachments/{*path}` returning raw bytes and the response content type.
    pub async fn fetch_attachment(
        &self,
        path: &AttachmentPath,
    ) -> Result<(Vec<u8>, String), ClientError> {
        let url = self.path_endpoint(&["v1", "attachments"], path.as_str(), None)?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(decode_error(status, resp).await);
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .unwrap_or_else(|| path.mime_type().to_owned());
        let bytes = resp.bytes().await?;
        Ok((bytes.to_vec(), content_type))
    }
    /// `GET /v1/pages`
    pub async fn list_pages(&self, folder: Option<&str>) -> Result<Vec<PageSummary>, ClientError> {
        let (pages, _) = self.list_pages_and_spreadsheets(folder).await?;
        Ok(pages)
    }

    /// `GET /v1/pages` returning both Pages and Spreadsheets in the folder scope.
    pub async fn list_pages_and_spreadsheets(
        &self,
        folder: Option<&str>,
    ) -> Result<(Vec<PageSummary>, Vec<SpreadsheetSummary>), ClientError> {
        let mut url = self.endpoint(&["v1", "pages"])?;
        if let Some(f) = folder {
            url.query_pairs_mut().append_pair("folder", f);
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: PageListEnvelope = decode_response(resp).await?;
        Ok((env.pages, env.spreadsheets))
    }

    /// `GET /v1/pages` filtered by optional folder and tag.
    pub async fn list_pages_by_tag(
        &self,
        folder: Option<&str>,
        tag: Option<&str>,
    ) -> Result<Vec<PageSummary>, ClientError> {
        let mut url = self.endpoint(&["v1", "pages"])?;
        {
            let mut q = url.query_pairs_mut();
            if let Some(f) = folder {
                q.append_pair("folder", f);
            }
            if let Some(t) = tag {
                q.append_pair("tag", t);
            }
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: PageListEnvelope = decode_response(resp).await?;
        Ok(env.pages)
    }

    /// `GET /v1/tags`
    pub async fn list_tags(&self) -> Result<Vec<TagSummary>, ClientError> {
        let url = self.endpoint(&["v1", "tags"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: TagListEnvelope = decode_response(resp).await?;
        Ok(env.tags)
    }

    /// `GET /v1/graph`
    pub async fn get_graph(&self) -> Result<VaultGraph, ClientError> {
        let url = self.endpoint(&["v1", "graph"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/pages/{*path}`
    pub async fn read_page(&self, target: &str) -> Result<Page, ClientError> {
        let url = self.path_endpoint(&["v1", "pages"], target, None)?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/activity` returns newest Vault activity entries.
    pub async fn list_activity(
        &self,
        limit: Option<usize>,
    ) -> Result<Vec<ActivityEntry>, ClientError> {
        let mut url = self.endpoint(&["v1", "activity"])?;
        if let Some(limit) = limit {
            url.query_pairs_mut()
                .append_pair("limit", &limit.to_string());
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: ActivityListEnvelope = decode_response(resp).await?;
        Ok(env.entries)
    }

    /// `GET /v1/pages/{*path}/history` lists stored snapshots newest first.
    pub async fn list_page_history(
        &self,
        path: &PagePath,
    ) -> Result<Vec<PageSnapshotSummary>, ClientError> {
        let url = self.page_history_endpoint(path, None, None)?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: PageHistoryEnvelope = decode_response(resp).await?;
        Ok(env.snapshots)
    }

    /// `GET /v1/pages/{*path}/history/{id}/diff` diffs a snapshot against the current page.
    pub async fn diff_page_snapshot(
        &self,
        path: &PagePath,
        snapshot_id: &str,
    ) -> Result<PageHistoryDiff, ClientError> {
        let url = self.page_history_endpoint(path, Some(snapshot_id), Some("diff"))?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `POST /v1/pages/{*path}/history/{id}/restore` restores a snapshot.
    pub async fn restore_page_snapshot(
        &self,
        path: &PagePath,
        snapshot_id: &str,
    ) -> Result<Page, ClientError> {
        let url = self.page_history_endpoint(path, Some(snapshot_id), Some("restore"))?;
        let resp = self.http.post(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/spreadsheets`
    pub async fn list_spreadsheets(&self) -> Result<Vec<SpreadsheetSummary>, ClientError> {
        self.list_spreadsheets_in(None).await
    }

    /// `GET /v1/spreadsheets` restricted to a folder and its descendants.
    pub async fn list_spreadsheets_in(
        &self,
        folder: Option<&str>,
    ) -> Result<Vec<SpreadsheetSummary>, ClientError> {
        let mut url = self.endpoint(&["v1", "spreadsheets"])?;
        if let Some(f) = folder {
            url.query_pairs_mut().append_pair("folder", f);
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: SpreadsheetListEnvelope = decode_response(resp).await?;
        Ok(env.spreadsheets)
    }

    /// `GET /v1/spreadsheets/{*path}` overview (or plain-text fallback when invalid).
    pub async fn read_spreadsheet(
        &self,
        path: &SpreadsheetPath,
    ) -> Result<SpreadsheetOverview, ClientError> {
        let url = self.path_endpoint(&["v1", "spreadsheets"], path.as_str(), None)?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/spreadsheets/{*path}/clipboard` compact copy snapshot of a range.
    pub async fn read_spreadsheet_clipboard(
        &self,
        path: &SpreadsheetPath,
        sheet: &str,
        range: CellRange,
    ) -> Result<rain_core::ClipboardBlock, ClientError> {
        let mut url =
            self.path_endpoint(&["v1", "spreadsheets"], path.as_str(), Some("clipboard"))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("sheet", sheet);
            q.append_pair("range", &range.to_string());
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/spreadsheets/{*path}/read` range cells (at most 2,000).
    pub async fn read_spreadsheet_cells(
        &self,
        path: &SpreadsheetPath,
        sheet: Option<&str>,
        range: Option<CellRange>,
        from: Option<CellRef>,
        limit: Option<usize>,
    ) -> Result<SpreadsheetCells, ClientError> {
        let mut url = self.path_endpoint(&["v1", "spreadsheets"], path.as_str(), Some("read"))?;
        {
            let mut q = url.query_pairs_mut();
            if let Some(sheet) = sheet {
                q.append_pair("sheet", sheet);
            }
            if let Some(range) = range {
                q.append_pair("range", &range.to_string());
            }
            if let Some(from) = from {
                q.append_pair("from", &from.to_string());
            }
            if let Some(limit) = limit {
                q.append_pair("limit", &limit.to_string());
            }
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/spreadsheets/{*path}/read` for an embedded block, defaulting to `A1:F12`.
    pub async fn read_spreadsheet_range(
        &self,
        path: &SpreadsheetPath,
        sheet: Option<&str>,
        range: Option<CellRange>,
    ) -> Result<SpreadsheetCells, ClientError> {
        let range = match range {
            Some(range) => range,
            None => CellRange::parse_a1("A1:F12").expect("default embed range is valid"),
        };
        self.read_spreadsheet_cells(path, sheet, Some(range), None, None)
            .await
    }

    /// `POST /v1/query` runs a structured Page query.
    pub async fn query_pages(&self, query: &PageQuery) -> Result<Vec<PageQueryRow>, ClientError> {
        let url = self.endpoint(&["v1", "query"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(query)
            .send()
            .await?;
        let env: QueryResponseEnvelope = decode_response(resp).await?;
        Ok(env.rows)
    }

    /// `GET /v1/views` lists saved database views.
    pub async fn list_views(&self) -> Result<Vec<SavedView>, ClientError> {
        let url = self.endpoint(&["v1", "views"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: ViewListEnvelope = decode_response(resp).await?;
        Ok(env.views)
    }

    /// `PUT /v1/views` inserts or updates a saved database view.
    pub async fn upsert_view(&self, view: &SavedView) -> Result<SavedView, ClientError> {
        let url = self.endpoint(&["v1", "views"])?;
        let resp = self
            .http
            .put(url)
            .bearer_auth(&self.token)
            .json(view)
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `DELETE /v1/views/{id}` removes a saved view, returning whether it existed.
    pub async fn delete_view(&self, id: &str) -> Result<bool, ClientError> {
        let url = self.endpoint(&["v1", "views", id])?;
        let resp = self
            .http
            .delete(url)
            .bearer_auth(&self.token)
            .send()
            .await?;
        let env: DeleteViewEnvelope = decode_response(resp).await?;
        Ok(env.deleted)
    }

    /// `GET /v1/git/status` inspects the Vault's local Git repository.
    pub async fn git_status(&self) -> Result<GitStatus, ClientError> {
        let url = self.endpoint(&["v1", "git", "status"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `POST /v1/git/init` initializes the Vault Git repository and ignore rules.
    pub async fn git_init(&self) -> Result<GitStatus, ClientError> {
        let url = self.endpoint(&["v1", "git", "init"])?;
        let resp = self.http.post(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `POST /v1/git/commit` creates a snapshot commit when the working tree is dirty.
    pub async fn git_commit(&self, message: Option<&str>) -> Result<GitCommitResult, ClientError> {
        let url = self.endpoint(&["v1", "git", "commit"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&GitCommitBody { message })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/git/sync` snapshots local changes, pulls remote commits, and pushes.
    pub async fn git_sync(&self) -> Result<GitSyncResult, ClientError> {
        let url = self.endpoint(&["v1", "git", "sync"])?;
        let resp = self.http.post(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `PATCH /v1/pages/{*path}/property` sets or removes a custom frontmatter property.
    pub async fn set_page_property(
        &self,
        path: &PagePath,
        key: &str,
        value: Option<&str>,
    ) -> Result<Page, ClientError> {
        let url = self.path_endpoint(&["v1", "pages"], path.as_str(), Some("property"))?;
        let resp = self
            .http
            .patch(url)
            .bearer_auth(&self.token)
            .json(&SetPagePropertyBody { key, value })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `GET /v1/spreadsheets/{*path}/stats` sum, average and filled count for a range.
    pub async fn spreadsheet_stats(
        &self,
        path: &SpreadsheetPath,
        sheet: Option<&str>,
        range: CellRange,
    ) -> Result<SpreadsheetStats, ClientError> {
        let mut url = self.path_endpoint(&["v1", "spreadsheets"], path.as_str(), Some("stats"))?;
        {
            let mut q = url.query_pairs_mut();
            if let Some(sheet) = sheet {
                q.append_pair("sheet", sheet);
            }
            q.append_pair("range", &range.to_string());
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/spreadsheets/{*path}/edge` keyboard data-edge destination.
    pub async fn spreadsheet_edge(
        &self,
        path: &SpreadsheetPath,
        sheet: Option<&str>,
        from: CellRef,
        direction: rain_core::EdgeDirection,
    ) -> Result<rain_core::SpreadsheetEdge, ClientError> {
        let mut url = self.path_endpoint(&["v1", "spreadsheets"], path.as_str(), Some("edge"))?;
        {
            let mut q = url.query_pairs_mut();
            if let Some(sheet) = sheet {
                q.append_pair("sheet", sheet);
            }
            q.append_pair("cell", &from.to_a1());
            q.append_pair(
                "direction",
                match direction {
                    rain_core::EdgeDirection::Up => "up",
                    rain_core::EdgeDirection::Down => "down",
                    rain_core::EdgeDirection::Left => "left",
                    rain_core::EdgeDirection::Right => "right",
                },
            );
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `POST /v1/spreadsheets` creates a new Spreadsheet with one empty Sheet.
    pub async fn create_spreadsheet(
        &self,
        path: &SpreadsheetPath,
        sheet_name: Option<&str>,
    ) -> Result<CreateSpreadsheetResponse, ClientError> {
        let url = self.endpoint(&["v1", "spreadsheets"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&CreateSpreadsheetBody { path, sheet_name })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// GET /v1/spreadsheets/{*path}/export returns exported bytes and the report.
    pub async fn export_spreadsheet(
        &self,
        path: &SpreadsheetPath,
        format: ExportFormat,
        sheet: Option<&str>,
    ) -> Result<ExportedSpreadsheet, ClientError> {
        self.export_spreadsheet_with_options(path, format, sheet, &ExportOptions::default())
            .await
    }

    /// GET /v1/spreadsheets/{*path}/export with explicit export options.
    pub async fn export_spreadsheet_with_options(
        &self,
        path: &SpreadsheetPath,
        format: ExportFormat,
        sheet: Option<&str>,
        options: &ExportOptions,
    ) -> Result<ExportedSpreadsheet, ClientError> {
        let mut url = self.path_endpoint(&["v1", "spreadsheets"], path.as_str(), Some("export"))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair(
                "format",
                match format {
                    ExportFormat::Xlsx => "xlsx",
                    ExportFormat::Csv => "csv",
                },
            );
            if let Some(sheet) = sheet {
                q.append_pair("sheet", sheet);
            }
            if options.csv_escape_formulas {
                q.append_pair("escape_formulas", "true");
            }
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(decode_error(status, resp).await);
        }
        let header = resp
            .headers()
            .get("x-rain-export-report")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| ClientError::Server {
                status: 500,
                message: "export response is missing its report".to_owned(),
            })?;
        let report_bytes = percent_decode(header).map_err(|message| ClientError::Server {
            status: 500,
            message,
        })?;
        let report: ExportReport =
            serde_json::from_slice(&report_bytes).map_err(ClientError::Json)?;
        let rev = resp
            .headers()
            .get("x-rain-export-rev")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        let bytes = resp.bytes().await?.to_vec();
        Ok(ExportedSpreadsheet { bytes, report, rev })
    }

    /// `POST /v1/spreadsheets/{*path}/import` saves imported `.sheet` text as a new Spreadsheet.
    pub async fn import_spreadsheet(
        &self,
        path: &SpreadsheetPath,
        text: &str,
    ) -> Result<CreateSpreadsheetResponse, ClientError> {
        let url = self.path_endpoint(&["v1", "spreadsheets"], path.as_str(), Some("import"))?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&ImportSpreadsheetBody { text })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/spreadsheets/{*path}/edit` applies an Edit Batch and returns results.
    pub async fn edit_spreadsheet(
        &self,
        path: &SpreadsheetPath,
        batch: &EditBatch,
    ) -> Result<EditSpreadsheetResponse, ClientError> {
        let url = self.path_endpoint(&["v1", "spreadsheets"], path.as_str(), Some("edit"))?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(batch)
            .send()
            .await?;
        decode_response(resp).await
    }

    /// Alias for [`Self::edit_spreadsheet`] matching the "apply an Edit Batch" seam.
    /// `POST /v1/spreadsheets/{*path}/rename`
    pub async fn rename_spreadsheet(
        &self,
        from: &SpreadsheetPath,
        to: &SpreadsheetPath,
        base_rev: Option<rain_core::SpreadsheetRevision>,
    ) -> Result<SpreadsheetSummary, ClientError> {
        let url = self.path_endpoint(&["v1", "spreadsheets"], from.as_str(), Some("rename"))?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&RenameSpreadsheetBody { to, base_rev })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `DELETE /v1/spreadsheets/{*path}`
    pub async fn delete_spreadsheet(
        &self,
        path: &SpreadsheetPath,
        permanent: bool,
    ) -> Result<(), ClientError> {
        let mut url = self.path_endpoint(&["v1", "spreadsheets"], path.as_str(), None)?;
        if permanent {
            url.query_pairs_mut().append_pair("permanent", "true");
        }
        let resp = self
            .http
            .delete(url)
            .bearer_auth(&self.token)
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(decode_error(status, resp).await)
        }
    }

    /// `POST /v1/pages`
    pub async fn create_page(
        &self,
        path: &PagePath,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Result<Page, ClientError> {
        let url = self.endpoint(&["v1", "pages"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&CreatePageBody { path, title, body })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/clip` converting a web page (or supplied HTML) into a Markdown Page.
    pub async fn clip_url(
        &self,
        url: &str,
        path: Option<&PagePath>,
        tags: &[String],
        html: Option<&str>,
    ) -> Result<Page, ClientError> {
        let endpoint = self.endpoint(&["v1", "clip"])?;
        let resp = self
            .http
            .post(endpoint)
            .bearer_auth(&self.token)
            .json(&ClipUrlBody {
                url,
                path: path.map(PagePath::as_str),
                tags,
                html,
            })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/import-markdown/plan` returning a dry-run plan without modifying the vault.
    pub async fn plan_markdown_import(
        &self,
        source_dir: &str,
        options: &MarkdownImportOptions,
    ) -> Result<MarkdownImportPlan, ClientError> {
        let endpoint = self.endpoint(&["v1", "import-markdown", "plan"])?;
        let resp = self
            .http
            .post(endpoint)
            .bearer_auth(&self.token)
            .json(&MarkdownImportBody {
                source_dir,
                options,
            })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/import-markdown/execute` importing Pages and attachments into the vault.
    pub async fn execute_markdown_import(
        &self,
        source_dir: &str,
        options: &MarkdownImportOptions,
    ) -> Result<MarkdownImportResult, ClientError> {
        let endpoint = self.endpoint(&["v1", "import-markdown", "execute"])?;
        let resp = self
            .http
            .post(endpoint)
            .bearer_auth(&self.token)
            .json(&MarkdownImportBody {
                source_dir,
                options,
            })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `PUT /v1/pages/{*path}` with structured frontmatter and blocks.
    pub async fn update_page_blocks(
        &self,
        path: &PagePath,
        frontmatter: &Frontmatter,
        blocks: &[Block],
        base_rev: Option<PageRevision>,
    ) -> Result<Page, ClientError> {
        let url = self.path_endpoint(&["v1", "pages"], path.as_str(), None)?;
        let resp = self
            .http
            .put(url)
            .bearer_auth(&self.token)
            .json(&UpdateBlocksBody {
                frontmatter,
                blocks,
                base_rev,
            })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `PUT /v1/pages/{*path}` with raw Markdown.
    pub async fn update_page_markdown(
        &self,
        path: &PagePath,
        markdown: &str,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, ClientError> {
        let url = self.path_endpoint(&["v1", "pages"], path.as_str(), None)?;
        let resp = self
            .http
            .put(url)
            .bearer_auth(&self.token)
            .json(&UpdateMarkdownBody { markdown, base_rev })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/pages/{*path}/append` with structured blocks.
    pub async fn append_blocks(
        &self,
        path: &PagePath,
        blocks: &[Block],
        base_rev: Option<PageRevision>,
    ) -> Result<Page, ClientError> {
        let url = self.path_endpoint(&["v1", "pages"], path.as_str(), Some("append"))?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&AppendBlocksBody { blocks, base_rev })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/pages/{*path}/append` with Markdown text.
    pub async fn append_markdown(
        &self,
        path: &PagePath,
        markdown: &str,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, ClientError> {
        let url = self.path_endpoint(&["v1", "pages"], path.as_str(), Some("append"))?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&AppendMarkdownBody { markdown, base_rev })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/pages/{*path}/rename`
    pub async fn rename_page(
        &self,
        from: &PagePath,
        to: &PagePath,
        update_links: bool,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, ClientError> {
        let url = self.path_endpoint(&["v1", "pages"], from.as_str(), Some("rename"))?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&RenamePageBody {
                to,
                update_links,
                base_rev,
            })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `DELETE /v1/pages/{*path}`
    pub async fn delete_page(&self, path: &PagePath, permanent: bool) -> Result<(), ClientError> {
        let mut url = self.path_endpoint(&["v1", "pages"], path.as_str(), None)?;
        if permanent {
            url.query_pairs_mut().append_pair("permanent", "true");
        }
        let resp = self
            .http
            .delete(url)
            .bearer_auth(&self.token)
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(decode_error(status, resp).await)
        }
    }

    /// `GET /v1/folders`
    pub async fn list_folders(&self) -> Result<Vec<FolderSummary>, ClientError> {
        let url = self.endpoint(&["v1", "folders"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: FolderListEnvelope = decode_response(resp).await?;
        Ok(env.folders)
    }

    /// `POST /v1/folders`
    pub async fn create_folder(
        &self,
        path: &FolderPath,
        icon: Option<&str>,
        color: Option<&str>,
    ) -> Result<FolderSummary, ClientError> {
        let url = self.endpoint(&["v1", "folders"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&CreateFolderBody { path, icon, color })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `PUT /v1/folders/{*path}`
    pub async fn update_folder_meta(
        &self,
        path: &FolderPath,
        icon: Option<&str>,
        color: Option<&str>,
    ) -> Result<FolderSummary, ClientError> {
        let url = self.path_endpoint(&["v1", "folders"], path.as_str(), None)?;
        let resp = self
            .http
            .put(url)
            .bearer_auth(&self.token)
            .json(&UpdateFolderMetaBody { icon, color })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/folders/{*path}/rename`
    pub async fn rename_folder(
        &self,
        from: &FolderPath,
        to: &FolderPath,
        update_links: bool,
    ) -> Result<FolderSummary, ClientError> {
        let url = self.path_endpoint(&["v1", "folders"], from.as_str(), Some("rename"))?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&RenameFolderBody { to, update_links })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `DELETE /v1/folders/{*path}`
    pub async fn delete_folder(
        &self,
        path: &FolderPath,
        permanent: bool,
    ) -> Result<(), ClientError> {
        let mut url = self.path_endpoint(&["v1", "folders"], path.as_str(), None)?;
        if permanent {
            url.query_pairs_mut().append_pair("permanent", "true");
        }
        let resp = self
            .http
            .delete(url)
            .bearer_auth(&self.token)
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(decode_error(status, resp).await)
        }
    }

    /// `GET /v1/todos`
    pub async fn list_todos(
        &self,
        filter: TodoFilter,
        page: Option<&PagePath>,
    ) -> Result<Vec<TodoItem>, ClientError> {
        self.list_todos_by_tag(filter, page, None).await
    }

    /// `GET /v1/todos` filtered by optional tag.
    pub async fn list_todos_by_tag(
        &self,
        filter: TodoFilter,
        page: Option<&PagePath>,
        tag: Option<&str>,
    ) -> Result<Vec<TodoItem>, ClientError> {
        let mut url = self.endpoint(&["v1", "todos"])?;
        let filter_str = match filter {
            TodoFilter::Open => "open",
            TodoFilter::Done => "done",
            TodoFilter::All => "all",
        };
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("filter", filter_str);
            if let Some(p) = page {
                q.append_pair("page", p.as_str());
            }
            if let Some(t) = tag {
                q.append_pair("tag", t);
            }
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: TodoListEnvelope = decode_response(resp).await?;
        Ok(env.todos)
    }

    /// `POST /v1/todos`
    pub async fn add_todo(
        &self,
        text: &str,
        page: Option<&PagePath>,
    ) -> Result<AddTodoResult, ClientError> {
        let url = self.endpoint(&["v1", "todos"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&AddTodoBody { text, page })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/todos/toggle`
    pub async fn toggle_todo(
        &self,
        page: &PagePath,
        block_index: usize,
        checked: Option<bool>,
        base_rev: Option<PageRevision>,
    ) -> Result<Page, ClientError> {
        let url = self.endpoint(&["v1", "todos", "toggle"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&ToggleTodoBody {
                page,
                block_index,
                checked,
                base_rev,
            })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `GET /v1/trash`
    pub async fn list_trash(&self) -> Result<Vec<TrashItem>, ClientError> {
        let url = self.endpoint(&["v1", "trash"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: TrashListEnvelope = decode_response(resp).await?;
        Ok(env.items)
    }

    /// `POST /v1/trash/{id}/restore`
    pub async fn restore_trash_item(
        &self,
        id: &str,
        dest: Option<&str>,
        rename_on_conflict: bool,
    ) -> Result<RestoreOutcome, ClientError> {
        let url = self.endpoint(&["v1", "trash", id, "restore"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&RestoreTrashBody {
                dest,
                rename_on_conflict,
            })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `DELETE /v1/trash/{id}`
    pub async fn delete_trash_item(&self, id: &str) -> Result<(), ClientError> {
        let url = self.endpoint(&["v1", "trash", id])?;
        let resp = self
            .http
            .delete(url)
            .bearer_auth(&self.token)
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(decode_error(status, resp).await)
        }
    }

    /// `DELETE /v1/trash`
    pub async fn empty_trash(&self) -> Result<usize, ClientError> {
        let url = self.endpoint(&["v1", "trash"])?;
        let resp = self
            .http
            .delete(url)
            .bearer_auth(&self.token)
            .send()
            .await?;
        let env: EmptyTrashEnvelope = decode_response(resp).await?;
        Ok(env.deleted)
    }

    /// `GET /v1/search` returning hits and the indexing-in-progress flag.
    pub async fn search_results(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<SearchResults, ClientError> {
        let mut url = self.endpoint(&["v1", "search"])?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("q", query);
            q.append_pair("limit", &limit.to_string());
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: SearchEnvelope = decode_response(resp).await?;
        Ok(SearchResults {
            hits: env.hits,
            indexing: env.indexing,
        })
    }

    /// `GET /v1/search` returning only the hits returned now.
    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, ClientError> {
        Ok(self.search_results(query, limit).await?.hits)
    }

    /// `GET /v1/backlinks/{*path}`
    pub async fn backlinks(&self, target: &str) -> Result<BacklinksBundle, ClientError> {
        let url = self.path_endpoint(&["v1", "backlinks"], target, None)?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/calendar/status`
    pub async fn calendar_status(&self) -> Result<CalendarStatusBundle, ClientError> {
        let url = self.endpoint(&["v1", "calendar", "status"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/calendar/sources`
    pub async fn list_calendars(&self) -> Result<Vec<CalendarSource>, ClientError> {
        let url = self.endpoint(&["v1", "calendar", "sources"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: CalendarSourcesEnvelope = decode_response(resp).await?;
        Ok(env.calendars)
    }

    /// `PUT /v1/calendar/preferences`
    pub async fn update_calendar_preferences(
        &self,
        enabled: Option<bool>,
        disabled_calendar_ids: Option<&std::collections::BTreeSet<String>>,
        events_folder: Option<&str>,
    ) -> Result<CalendarStatusBundle, ClientError> {
        let url = self.endpoint(&["v1", "calendar", "preferences"])?;
        let resp = self
            .http
            .put(url)
            .bearer_auth(&self.token)
            .json(&UpdateCalendarPreferencesBody {
                enabled,
                disabled_calendar_ids,
                events_folder,
            })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/calendar/request-access`
    pub async fn request_calendar_access(&self) -> Result<CalendarStatusBundle, ClientError> {
        let url = self.endpoint(&["v1", "calendar", "request-access"])?;
        let resp = self.http.post(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `POST /v1/calendar/sync`
    pub async fn sync_calendar(&self) -> Result<CalendarStatusBundle, ClientError> {
        let url = self.endpoint(&["v1", "calendar", "sync"])?;
        let resp = self.http.post(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `GET /v1/calendar/events`
    pub async fn list_calendar_events(
        &self,
        from: Option<&str>,
        to: Option<&str>,
        include_disabled: bool,
    ) -> Result<CalendarEventsBundle, ClientError> {
        let mut url = self.endpoint(&["v1", "calendar", "events"])?;
        {
            let mut q = url.query_pairs_mut();
            if let Some(f) = from {
                q.append_pair("from", f);
            }
            if let Some(t) = to {
                q.append_pair("to", t);
            }
            if include_disabled {
                q.append_pair("include_disabled", "true");
            }
        }
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `POST /v1/calendar/event-note`
    pub async fn create_event_note(&self, event_uid: &str) -> Result<Page, ClientError> {
        let url = self.endpoint(&["v1", "calendar", "event-note"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&CreateEventNoteBody { event_uid })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/daily` opening or creating the Daily Note for `date` (defaults to today).
    pub async fn open_or_create_daily_note(
        &self,
        date: Option<&str>,
    ) -> Result<DailyNoteResponse, ClientError> {
        let url = self.endpoint(&["v1", "daily"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&OpenDailyNoteBody { date })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `GET /v1/daily/preferences`
    pub async fn daily_preferences(&self) -> Result<DailyNotesPreferences, ClientError> {
        let url = self.endpoint(&["v1", "daily", "preferences"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `PUT /v1/daily/preferences`
    pub async fn update_daily_preferences(
        &self,
        folder: &str,
    ) -> Result<DailyNotesPreferences, ClientError> {
        let url = self.endpoint(&["v1", "daily", "preferences"])?;
        let resp = self
            .http
            .put(url)
            .bearer_auth(&self.token)
            .json(&UpdateDailyPreferencesBody { folder })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `GET /v1/templates`
    pub async fn list_templates(&self) -> Result<TemplatesBundle, ClientError> {
        let url = self.endpoint(&["v1", "templates"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        decode_response(resp).await
    }

    /// `PUT /v1/templates/preferences`
    pub async fn update_template_preferences(
        &self,
        prefs: &TemplatePreferences,
    ) -> Result<TemplatePreferences, ClientError> {
        let url = self.endpoint(&["v1", "templates", "preferences"])?;
        let resp = self
            .http
            .put(url)
            .bearer_auth(&self.token)
            .json(prefs)
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/templates/apply`
    pub async fn create_page_from_template(
        &self,
        dest: &PagePath,
        template: &PagePath,
        title: Option<&str>,
    ) -> Result<Page, ClientError> {
        let url = self.endpoint(&["v1", "templates", "apply"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&ApplyTemplateBody {
                template,
                path: dest,
                title,
            })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `POST /v1/pair/start`
    pub async fn pair_start(&self, host: Option<&str>) -> Result<PairStartInfo, ClientError> {
        let url = self.endpoint(&["v1", "pair", "start"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(&PairStartBody { host })
            .send()
            .await?;
        decode_response(resp).await
    }

    /// `GET /v1/devices`
    pub async fn list_devices(&self) -> Result<Vec<DeviceInfo>, ClientError> {
        let url = self.endpoint(&["v1", "devices"])?;
        let resp = self.http.get(url).bearer_auth(&self.token).send().await?;
        let env: DeviceListEnvelope = decode_response(resp).await?;
        Ok(env.devices)
    }

    /// `DELETE /v1/devices/{id}`
    pub async fn revoke_device(&self, id: &str) -> Result<(), ClientError> {
        let url = self.endpoint(&["v1", "devices", id])?;
        let resp = self
            .http
            .delete(url)
            .bearer_auth(&self.token)
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(decode_error(status, resp).await)
        }
    }

    /// Sends a raw JSON-RPC 2.0 request to `POST /mcp` and returns the JSON response.
    pub async fn mcp_call(&self, request: &Value) -> Result<Option<Value>, ClientError> {
        let url = self.endpoint(&["mcp"])?;
        let resp = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .json(request)
            .send()
            .await?;
        let status = resp.status();
        if status == StatusCode::ACCEPTED {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(decode_error(status, resp).await);
        }
        let val: Value = resp.json().await?;
        Ok(Some(val))
    }

    /// Opens an auto-reconnecting WebSocket subscription to `/v1/events`.
    pub fn subscribe_events(&self) -> Result<EventSubscription, ClientError> {
        EventSubscription::spawn(&self.base_url, &self.token)
    }

    fn endpoint(&self, segments: &[&str]) -> Result<Url, ClientError> {
        let mut url =
            Url::parse(&self.base_url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|()| ClientError::InvalidUrl("base URL cannot be a base".to_owned()))?;
            segs.pop_if_empty();
            for s in segments {
                segs.push(s);
            }
        }
        Ok(url)
    }

    fn page_history_endpoint(
        &self,
        path: &PagePath,
        snapshot_id: Option<&str>,
        suffix: Option<&str>,
    ) -> Result<Url, ClientError> {
        let mut url =
            Url::parse(&self.base_url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|()| ClientError::InvalidUrl("base URL cannot be a base".to_owned()))?;
            segs.pop_if_empty();
            segs.push("v1").push("pages");
            for segment in path.as_str().trim_matches('/').split('/') {
                if !segment.is_empty() {
                    segs.push(segment);
                }
            }
            segs.push("history");
            if let Some(id) = snapshot_id {
                segs.push(id);
            }
            if let Some(suffix) = suffix {
                segs.push(suffix);
            }
        }
        Ok(url)
    }

    fn path_endpoint(
        &self,
        prefix: &[&str],
        rel_path: &str,
        suffix: Option<&str>,
    ) -> Result<Url, ClientError> {
        let mut url =
            Url::parse(&self.base_url).map_err(|e| ClientError::InvalidUrl(e.to_string()))?;
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|()| ClientError::InvalidUrl("base URL cannot be a base".to_owned()))?;
            segs.pop_if_empty();
            for s in prefix {
                segs.push(s);
            }
            for s in rel_path.trim_matches('/').split('/') {
                if !s.is_empty() {
                    segs.push(s);
                }
            }
            if let Some(suf) = suffix {
                segs.push(suf);
            }
        }
        Ok(url)
    }
}

fn percent_decode(text: &str) -> Result<Vec<u8>, String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err("invalid percent encoding in export report".to_owned());
            }
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3])
                .map_err(|_| "invalid percent encoding in export report".to_owned())?;
            let value = u8::from_str_radix(hex, 16)
                .map_err(|_| "invalid percent encoding in export report".to_owned())?;
            out.push(value);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    Ok(out)
}

async fn decode_response<T: DeserializeOwned>(resp: Response) -> Result<T, ClientError> {
    let status = resp.status();
    if status.is_success() {
        let body = resp.json::<T>().await?;
        Ok(body)
    } else {
        Err(decode_error(status, resp).await)
    }
}

async fn decode_error(status: StatusCode, resp: Response) -> ClientError {
    let text = resp.text().await.unwrap_or_default();
    if status == StatusCode::CONFLICT
        && let Ok(conflict) = serde_json::from_str::<ConflictEnvelope>(&text)
    {
        return ClientError::Conflict {
            current_rev: conflict.current_rev,
            current_page: Box::new(conflict.current_page),
        };
    }
    if status == StatusCode::CONFLICT
        && let Ok(conflict) = serde_json::from_str::<SpreadsheetConflictEnvelope>(&text)
    {
        return ClientError::SpreadsheetConflict {
            current_rev: conflict.current_rev,
            cells: conflict.cells,
            reason: conflict.reason,
        };
    }

    if status == StatusCode::BAD_REQUEST
        && let Ok(refused) = serde_json::from_str::<ResultChangeEnvelope>(&text)
    {
        return ClientError::ResultChangeRefused {
            message: refused.error,
            changes: refused.changes,
            total: refused.total,
        };
    }
    let message = serde_json::from_str::<ErrorEnvelope>(&text)
        .map(|e| e.error)
        .unwrap_or(text);

    match status {
        StatusCode::UNAUTHORIZED => ClientError::Unauthorized(message),
        StatusCode::TOO_MANY_REQUESTS => ClientError::RateLimited(message),
        StatusCode::NOT_FOUND => ClientError::NotFound(message),
        StatusCode::BAD_REQUEST => ClientError::BadRequest(message),
        other => ClientError::Server {
            status: other.as_u16(),
            message,
        },
    }
}
