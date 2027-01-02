//! Authenticated REST and job SSE transport for the embedded loopback host.
//! Only fixed messages reach the UI. Network errors can contain full URLs.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use reqwest::header::{self, HeaderMap, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::fs;
use tokio::io::AsyncReadExt;

use crate::generated::{
    ProductAttachmentStatus, ProductAttachmentUploadResponse, ProductEvent, ProductMessage,
    ProductMessagesResponse, ProductSession, ProductSessionsResponse, ProductWorkspace,
    ProductWorkspacesResponse,
};

type ApiResult<T> = Result<T, &'static str>;
const INVALID: &str = "服务返回的数据不完整，请刷新核对。";
const DISCONNECTED: &str = "无法连接本地 Rove 服务，请重试。";
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_UPLOAD_BYTES: u64 = 20 * 1024 * 1024;
const ATTACHMENT_UNREADABLE: &str = "无法读取附件，请选择普通文件。";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Receipt {
    pub id: String,
    pub seq: i64,
}

#[derive(Clone)]
pub(super) struct Api {
    client: Client,
    base: Url,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Attachment {
    pub id: String,
    pub name: String,
    pub warnings: Vec<String>,
}

// Canonical Crockford ULIDs only. The generated schemas represent IDs as
// strings and cannot prevent an untrusted ID from changing the request path.
fn checked_id(id: &str) -> ApiResult<&str> {
    if id.len() == 26
        && id.as_bytes()[0] <= b'7'
        && id
            .bytes()
            .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b))
    {
        Ok(id)
    } else {
        Err(INVALID)
    }
}

fn trimmed_feedback(feedback: Option<&str>) -> Option<&str> {
    feedback.map(str::trim).filter(|text| !text.is_empty())
}

async fn request(builder: RequestBuilder) -> ApiResult<Response> {
    let response = builder.send().await.map_err(|_| DISCONNECTED)?;
    match response.status() {
        StatusCode::OK | StatusCode::CREATED => Ok(response),
        StatusCode::UNAUTHORIZED => Err("本地服务认证失败，请重新启动 Rove。"),
        StatusCode::FORBIDDEN => Err("本地服务拒绝了这项操作，请检查权限。"),
        StatusCode::NOT_FOUND => Err("找不到该项目，请刷新。"),
        StatusCode::CONFLICT => Err("当前状态已更改，请刷新后核对。"),
        StatusCode::PAYLOAD_TOO_LARGE => Err("内容超出大小限制。"),
        StatusCode::TOO_MANY_REQUESTS => Err("请求过于频繁，请稍后重试。"),
        _ => Err("本地服务未能完成请求，请检查输入并刷新。"),
    }
}

async fn body(builder: RequestBuilder) -> ApiResult<String> {
    let mut response = request(builder.timeout(TIMEOUT)).await?;
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| DISCONNECTED)? {
        if buf.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err("响应过大，无法完整读取。请在 Rove Web 中查看。");
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|_| INVALID)
}

async fn decode<T: DeserializeOwned>(builder: RequestBuilder) -> ApiResult<T> {
    serde_json::from_str(&body(builder).await?).map_err(|_| INVALID)
}

impl Api {
    pub(super) fn new(addr: SocketAddr, token: String) -> ApiResult<Self> {
        if !addr.ip().is_loopback() || addr.port() == 0 || token.trim().is_empty() {
            return Err("无效的本地连接配置。");
        }
        let base = Url::parse(&format!("http://{addr}/")).map_err(|_| INVALID)?;
        let mut auth = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| INVALID)?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, auth);
        let client = Client::builder()
            .default_headers(headers)
            .redirect(Policy::none())
            .no_proxy()
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            // The server sends an idle SSE keep-alive every 15 seconds.
            .read_timeout(Duration::from_secs(45))
            .build()
            .map_err(|_| DISCONNECTED)?;
        Ok(Self { client, base })
    }

    fn url(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        url.set_path(path);
        url
    }

    pub(super) async fn workspaces(&self) -> ApiResult<Vec<ProductWorkspace>> {
        let page: ProductWorkspacesResponse =
            decode(self.client.get(self.url("product/workspaces"))).await?;
        for workspace in &page.workspaces {
            checked_id(&workspace.id)?;
        }
        Ok(page.workspaces)
    }

    pub(super) async fn sessions(&self, workspace: &str) -> ApiResult<Vec<ProductSession>> {
        let mut url = self.url("product/sessions");
        let mut sessions = Vec::new();
        let mut cursors = HashSet::new();
        let mut ids = HashSet::new();
        let mut cursor = None;
        checked_id(workspace)?;
        loop {
            url.query_pairs_mut()
                .clear()
                .append_pair("workspace_id", workspace)
                .append_pair("limit", "200");
            if let Some(value) = cursor.as_deref() {
                url.query_pairs_mut().append_pair("cursor", value);
            }
            let page: ProductSessionsResponse = decode(self.client.get(url.clone())).await?;
            for session in page.sessions {
                if session.workspace_id != workspace {
                    return Err(INVALID);
                }
                if ids.insert(checked_id(&session.id)?.to_owned()) {
                    sessions.push(session);
                }
            }
            cursor = page.next_cursor.flatten();
            let Some(value) = &cursor else {
                return Ok(sessions);
            };
            if value.is_empty()
                || value.len() > 1024
                || !cursors.insert(value.clone())
                || cursors.len() >= 128
            {
                return Err(INVALID);
            }
        }
    }

    pub(super) async fn create_workspace(&self, path: &str) -> ApiResult<ProductWorkspace> {
        let path = Path::new(path);
        if !path.is_absolute() {
            return Err("请选择绝对路径。");
        }
        let root = fs::canonicalize(path)
            .await
            .map_err(|_| "无法打开此目录。")?;
        // The API upserts by canonical root. Opening an existing workspace
        // should preserve its kind, custom display name and pinned flag.
        if let Some(existing) = self
            .workspaces()
            .await?
            .into_iter()
            .find(|item| Path::new(&item.canonical_root) == root)
        {
            return Ok(existing);
        }
        let kind = if fs::try_exists(root.join(".git"))
            .await
            .map_err(|_| "无法读取此目录。")?
        {
            "repo"
        } else {
            "folder"
        };
        let workspace: ProductWorkspace = decode(
            self.client
                .post(self.url("product/workspaces"))
                .json(&json!({"root": path, "kind": kind})),
        )
        .await?;
        checked_id(&workspace.id)?;
        Ok(workspace)
    }

    pub(super) async fn create_session(&self, workspace: &str) -> ApiResult<ProductSession> {
        let session: ProductSession = decode(
            self.client
                .post(self.url("product/sessions"))
                .json(&json!({"workspace_id": checked_id(workspace)?})),
        )
        .await?;
        checked_id(&session.id)?;
        if session.workspace_id != workspace {
            return Err(INVALID);
        }
        Ok(session)
    }

    pub(super) async fn transcript(&self, session: &str, before: Option<u64>) -> ApiResult<String> {
        let mut url = self.url(&format!(
            "product/sessions/{}/transcript",
            checked_id(session)?
        ));
        url.set_query(Some("event_contract=4&limit_runs=8"));
        if let Some(ordinal) = before {
            url.query_pairs_mut()
                .append_pair("before_ordinal", &ordinal.to_string());
        }
        body(self.client.get(url)).await
    }

    pub(super) async fn state(&self, job: &str) -> ApiResult<String> {
        body(
            self.client
                .get(self.url(&format!("jobs/{}/state", checked_id(job)?))),
        )
        .await
    }

    /// Only the explicit native file picker supplies a path. Send the basename
    /// and bounded bytes to the existing server-side type and quota checks.
    pub(super) async fn upload(&self, session: &str, path: &Path) -> ApiResult<Attachment> {
        let mut url = self.url(&format!(
            "product/sessions/{}/attachments",
            checked_id(session)?
        ));
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("附件名称无效。")?;
        if !path.is_absolute() {
            return Err(ATTACHMENT_UNREADABLE);
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        #[cfg(windows)]
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
        let file = options
            .open(path)
            .await
            .map_err(|_| ATTACHMENT_UNREADABLE)?;
        let metadata = file.metadata().await.map_err(|_| ATTACHMENT_UNREADABLE)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(ATTACHMENT_UNREADABLE);
            }
        }
        if !metadata.is_file() {
            return Err(ATTACHMENT_UNREADABLE);
        }
        let mut bytes = Vec::new();
        file.take(MAX_UPLOAD_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| ATTACHMENT_UNREADABLE)?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_UPLOAD_BYTES {
            return Err("附件不能为空，且不能超过 20 MiB。");
        }
        let size = bytes.len() as u64;
        url.query_pairs_mut().append_pair("name", name);
        let receipt: ProductAttachmentUploadResponse = decode(
            self.client
                .post(url)
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .body(bytes),
        )
        .await?;
        checked_id(&receipt.attachment_id)?;
        if receipt.product_session_id != session
            || receipt.size != size
            || !matches!(receipt.status, ProductAttachmentStatus::Staged)
        {
            return Err(INVALID);
        }
        Ok(Attachment {
            id: receipt.attachment_id,
            name: name.to_owned(),
            warnings: receipt.warnings,
        })
    }

    pub(super) async fn send(
        &self,
        session: &str,
        content: &str,
        key: &str,
        attachments: &[Attachment],
    ) -> ApiResult<Receipt> {
        let url = self.url(&format!(
            "product/sessions/{}/messages",
            checked_id(session)?
        ));
        let refs: Vec<_> = attachments
            .iter()
            .map(|item| json!({"attachment_id": item.id, "name": item.name}))
            .collect();
        let message: ProductMessage = decode(self.client.post(url).json(&json!({
            "content": content, "idempotency_key": key, "attachments": refs,
        })))
        .await?;
        if message.product_session_id != session || message.seq <= 0 {
            return Err(INVALID);
        }
        checked_id(&message.id)?;
        Ok(Receipt {
            id: message.id,
            seq: message.seq,
        })
    }

    /// The ledger has a stable per-session sequence, even when an unrelated
    /// job is running or the original turn has fallen outside the latest page.
    pub(super) async fn message(
        &self,
        session: &str,
        receipt: &Receipt,
    ) -> ApiResult<ProductMessage> {
        let mut url = self.url(&format!(
            "product/sessions/{}/messages",
            checked_id(session)?
        ));
        url.query_pairs_mut()
            .append_pair("after_seq", &(receipt.seq - 1).to_string())
            .append_pair("limit", "1");
        let page: ProductMessagesResponse = decode(self.client.get(url)).await?;
        let message = page.messages.into_iter().next().ok_or(INVALID)?;
        if message.product_session_id != session
            || message.seq != receipt.seq
            || message.id != receipt.id
        {
            return Err(INVALID);
        }
        Ok(message)
    }

    pub(super) async fn cancel(&self, job: &str) -> ApiResult<()> {
        let job = checked_id(job)?;
        let builder = self.client.post(self.url(&format!("jobs/{job}/cancel")));
        request(builder.timeout(TIMEOUT)).await?;
        Ok(())
    }

    pub(super) async fn decide_tool(
        &self,
        job: &str,
        id: &str,
        accept: bool,
        feedback: Option<&str>,
    ) -> ApiResult<()> {
        let job = checked_id(job)?;
        let id = checked_id(id)?;
        let body = if accept {
            json!({"decision": "approve"})
        } else if let Some(feedback) = trimmed_feedback(feedback) {
            json!({"decision": "reject", "feedback": feedback})
        } else {
            json!({"decision": "reject"})
        };
        let builder = self
            .client
            .post(self.url(&format!("jobs/{job}/approvals/{id}")))
            .json(&body);
        request(builder.timeout(TIMEOUT)).await?;
        Ok(())
    }

    pub(super) async fn decide_plan(
        &self,
        job: &str,
        id: &str,
        action: &str,
        mode: Option<&str>,
        feedback: Option<&str>,
    ) -> ApiResult<()> {
        let job = checked_id(job)?;
        let id = checked_id(id)?;
        let mut body = serde_json::Map::new();
        match action {
            "approve" => {
                let mode = mode
                    .map(str::trim)
                    .filter(|m| matches!(*m, "ask" | "auto" | "never"))
                    .ok_or(INVALID)?;
                body.insert("action".into(), json!("approve"));
                body.insert("mode".into(), json!(mode));
            }
            "revise" | "end_discussion" | "reject" => {
                body.insert("action".into(), json!(action));
            }
            _ => return Err(INVALID),
        }
        if let Some(feedback) = trimmed_feedback(feedback) {
            body.insert("feedback".into(), json!(feedback));
        }
        let builder = self
            .client
            .post(self.url(&format!("jobs/{job}/plan-approvals/{id}")))
            .json(&serde_json::Value::Object(body));
        request(builder.timeout(TIMEOUT)).await?;
        Ok(())
    }

    pub(super) async fn answer(&self, job: &str, id: &str, answer: &str) -> ApiResult<()> {
        let url = self.url(&format!(
            "jobs/{}/inputs/{}",
            checked_id(job)?,
            checked_id(id)?
        ));
        request(
            self.client
                .post(url)
                .json(&json!({"answer": answer}))
                .timeout(TIMEOUT),
        )
        .await?;
        Ok(())
    }

    pub(super) async fn events(&self, job: &str, after: u64) -> ApiResult<Events> {
        let url = self.url(&format!("jobs/{}/events", checked_id(job)?));
        self.open_events(
            self.client.get(url).header("last-event-id", after),
            Some(after),
        )
        .await
    }

    pub(super) async fn product_events(&self) -> ApiResult<Events> {
        self.open_events(self.client.get(self.url("product/events")), None)
            .await
    }

    async fn open_events(&self, open: RequestBuilder, after: Option<u64>) -> ApiResult<Events> {
        let open = open.header(header::ACCEPT, "text/event-stream");
        let response = tokio::time::timeout(TIMEOUT, request(open))
            .await
            .map_err(|_| DISCONNECTED)??;
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next());
        if mime != Some("text/event-stream") {
            return Err(INVALID);
        }
        Ok(Events {
            response,
            frames: Frames::new(after),
        })
    }
}

pub(super) struct Events {
    response: Response,
    frames: Frames,
}

impl Events {
    pub(super) async fn session_changed(&mut self, session: &str) -> ApiResult<()> {
        loop {
            let (seq, data) = self.next().await?;
            let event: ProductEvent = serde_json::from_str(&data).map_err(|_| INVALID)?;
            if u64::try_from(event.seq).ok() != Some(seq) {
                return Err(INVALID);
            }
            if event.session_id.flatten().as_deref() == Some(session) {
                return Ok(());
            }
        }
    }

    pub(super) async fn next(&mut self) -> ApiResult<(u64, String)> {
        loop {
            if let Some(event) = self.frames.next()? {
                return Ok(event);
            }
            // EOF is ambiguous. Only a canonical terminal event confirms the
            // end of a job, so let the caller reconcile the job state.
            let chunk = self
                .response
                .chunk()
                .await
                .map_err(|_| DISCONNECTED)?
                .ok_or(DISCONNECTED)?;
            self.frames.bytes.extend_from_slice(&chunk);
        }
    }
}

struct Frames {
    bytes: Vec<u8>,
    scan: usize,
    cursor: u64,
    contiguous: bool,
}

impl Frames {
    fn new(after: Option<u64>) -> Self {
        Self {
            bytes: Vec::new(),
            scan: 0,
            cursor: after.unwrap_or(0),
            contiguous: after.is_some(),
        }
    }

    // Decode UTF-8 only after a complete LF or CRLF frame arrives. Keep the
    // scan offset across network chunks to bound work for fragmented events.
    fn next(&mut self) -> ApiResult<Option<(u64, String)>> {
        while self.scan < self.bytes.len() {
            self.scan += 1;
            if self.scan > MAX_FRAME_BYTES {
                return Err(INVALID);
            }
            let bytes = &self.bytes[..self.scan];
            if !bytes.ends_with(b"\n\n") && !bytes.ends_with(b"\n\r\n") {
                continue;
            }
            let frame = std::str::from_utf8(bytes).map_err(|_| INVALID)?;
            let mut id = None;
            let mut data = Vec::new();
            for line in frame.lines() {
                if let Some(value) = line.strip_prefix("id:") {
                    let raw = value.trim_start();
                    if id.is_some() || !raw.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(INVALID);
                    }
                    id = Some(raw.parse::<u64>().map_err(|_| INVALID)?);
                } else if let Some(value) = line.strip_prefix("data:") {
                    data.push(value.strip_prefix(' ').unwrap_or(value));
                }
            }
            let payload = (!data.is_empty()).then(|| data.join("\n"));
            self.bytes.drain(..self.scan);
            self.scan = 0;
            if let Some(payload) = payload {
                let seq = id.ok_or(INVALID)?;
                if seq <= self.cursor || (self.contiguous && seq - self.cursor != 1) {
                    return Err(INVALID);
                }
                self.cursor = seq;
                return Ok(Some((seq, payload)));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_servers_and_canonical_ids() {
        assert!(Api::new("192.0.2.1:1234".parse().unwrap(), String::new()).is_err());
        assert!(checked_id("01J8Z0M6Q3W9F2V7B4K1N5T8XA").is_ok());
        for invalid in [
            "81J8Z0M6Q3W9F2V7B4K1N5T8XA",
            "01J8Z0M6Q3W9F2V7B4K1N5T8XI",
            "../cancel",
        ] {
            assert!(checked_id(invalid).is_err());
        }
    }

    #[test]
    fn fragmented_sse_keeps_utf8_multiline_data_and_coalesced_frames() {
        let mut frames = Frames::new(Some(7));
        let bytes =
            ": keep-alive\r\n\r\nid: 8\r\ndata: 你好\r\ndata:  two\r\n\r\nid:9\ndata:done\n\n"
                .as_bytes();
        for byte in &bytes[..30] {
            frames.bytes.push(*byte);
            assert_eq!(frames.next(), Ok(None));
        }
        frames.bytes.extend_from_slice(&bytes[30..]);
        assert_eq!(frames.next(), Ok(Some((8, "你好\n two".into()))));
        assert_eq!(frames.next(), Ok(Some((9, "done".into()))));
        assert_eq!(frames.next(), Ok(None));
    }

    #[test]
    fn incomplete_or_out_of_order_frames_require_reconciliation() {
        for frame in [
            "data: x\n\n",
            "id: 4\nid: 4\ndata: x\n\n",
            "id: 3\ndata: x\n\n",
            "id: 5\ndata: x\n\n",
        ] {
            let mut frames = Frames::new(Some(3));
            frames.bytes.extend_from_slice(frame.as_bytes());
            assert!(frames.next().is_err());
        }
        let mut frames = Frames::new(Some(0));
        frames.bytes.resize(MAX_FRAME_BYTES + 1, b'a');
        assert!(frames.next().is_err());
    }
}
