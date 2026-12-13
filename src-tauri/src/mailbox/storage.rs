//! DeviceStore stays on this machine even if the user syncs their config directory.
//! Never attach this database to the application database or include it in exports.
use super::MailboxConfig;
use crate::{live::engine::DeviceStore, AppError};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde::Serialize;
use std::{fs, path::PathBuf};

const CHANNELS: i64 = 64;
const KEEP: i64 = 500;
const CHANNEL_BYTES: i64 = 1024 * 1024;
const READ_BYTES: usize = 256 * 1024;
pub(super) const TEXT_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug)]
pub(super) struct Scope {
    pub folder: String,
    pub channel: String,
}

#[derive(Serialize)]
pub struct Channel {
    folder: String,
    name: String,
    messages: i64,
    last_id: i64,
    last: String,
}

#[derive(Default, Serialize)]
pub struct Message {
    pub(super) id: i64,
    pub(super) at: String,
    pub(super) agent: String,
    #[serde(rename = "as", skip_serializing_if = "String::is_empty")]
    pub(super) role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reply_to: Option<i64>,
    pub(super) text: String,
}

#[derive(Serialize)]
pub struct Page {
    pub(super) messages: Vec<Message>,
    pub(super) next: i64,
    pub(super) more: bool,
    pub(super) has_older: bool,
}

pub(super) fn path() -> PathBuf {
    DeviceStore::for_device().file("mailbox.db")
}

fn open() -> Result<Connection, AppError> {
    let file = path();
    let dir = crate::config::get_default_app_config_dir();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        crate::config::ensure_private_default_app_config_dir(&dir)?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)
        {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(AppError::io(&file, err)),
        }
    }
    #[cfg(not(unix))]
    fs::create_dir_all(&dir).map_err(|err| AppError::io(&dir, err))?;
    // macOS temporary directories can have a symlinked /var ancestor.
    // Resolve the parent while still refusing a symlink as the database file.
    #[cfg(unix)]
    let file = dir
        .canonicalize()
        .map_err(|err| AppError::io(&dir, err))?
        .join("mailbox.db");
    let db =
        Connection::open_with_flags(file, OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.execute_batch(
        "PRAGMA secure_delete=ON;
         CREATE TABLE IF NOT EXISTS messages(
             id INTEGER PRIMARY KEY AUTOINCREMENT, folder TEXT NOT NULL, channel TEXT NOT NULL,
             created INTEGER NOT NULL, agent TEXT NOT NULL, role TEXT NOT NULL, reply_to INTEGER,
             body TEXT NOT NULL, bytes INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS channel_messages ON messages(folder,channel,id);
         CREATE INDEX IF NOT EXISTS expiration ON messages(created);",
    )?;
    Ok(db)
}

// No database lock or connection lives across a wait. A single transaction also
// serializes the capacity check, reply lookup and trimming with other writers.
pub(super) async fn run<T: Send + 'static>(
    tool: Option<&'static str>,
    operation: impl FnOnce(&Connection) -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tokio::task::spawn_blocking(move || {
        let mut db = open()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let config = crate::settings::mailbox_config();
        if tool.is_some_and(|name| !config.enabled || config.disabled_tools.contains(name)) {
            return Err(AppError::Message("Mailbox disabled".into()));
        }
        prune(&tx, &config)?;
        let result = operation(&tx)?;
        tx.commit()?;
        Ok(result)
    })
    .await
    .map_err(|_| AppError::Message("Mailbox worker stopped".into()))?
}

fn prune(db: &Connection, config: &MailboxConfig) -> Result<(), AppError> {
    let cutoff = chrono::Utc::now().timestamp_millis()
        - i64::from(config.retention_days.clamp(1, 365)) * 86_400_000;
    db.execute("DELETE FROM messages WHERE created <= ?1", [cutoff])?;
    Ok(())
}

pub(super) fn list(db: &Connection, folder: Option<&str>) -> Result<Vec<Channel>, AppError> {
    let mut stmt = db.prepare(
        "SELECT folder, channel, count(*), max(id), created
         FROM messages WHERE ?1 IS NULL OR folder = ?1
         GROUP BY folder, channel ORDER BY max(id) DESC",
    )?;
    let rows = stmt.query_map([folder], |row| {
        Ok(Channel {
            folder: row.get(0)?,
            name: row.get(1)?,
            messages: row.get(2)?,
            last_id: row.get(3)?,
            last: stamp(row.get(4)?),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn stamp(millis: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl Scope {
    pub(super) fn latest(&self, db: &Connection) -> Result<i64, AppError> {
        Ok(db.query_row(
            "SELECT coalesce(max(id),0) FROM messages WHERE folder=?1 AND channel=?2",
            params![self.folder, self.channel],
            |row| row.get(0),
        )?)
    }

    pub(super) fn post(&self, db: &Connection, mut msg: Message) -> Result<Message, AppError> {
        if self.latest(db)? == 0 {
            let count: i64 = db.query_row(
                "SELECT count(*) FROM (SELECT 1 FROM messages GROUP BY folder, channel)",
                [],
                |row| row.get(0),
            )?;
            if count >= CHANNELS {
                return Err(AppError::Message(
                    "Mailbox full. Clear an unused channel in CC Switch.".into(),
                ));
            }
        }
        if let Some(parent) = msg.reply_to {
            let found: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE folder=?1 AND channel=?2 AND id=?3)",
                params![self.folder, self.channel, parent],
                |row| row.get(0),
            )?;
            if !found {
                return Err(AppError::Message(
                    "reply_to must refer to a message in this channel and folder".into(),
                ));
            }
        }
        let now = chrono::Utc::now().timestamp_millis();
        let bytes = (msg.text.len()
            + msg.agent.len()
            + msg.role.len()
            + self.folder.len()
            + self.channel.len()) as i64;
        db.execute(
            "INSERT INTO messages(folder,channel,created,agent,role,reply_to,body,bytes)
                    VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                self.folder,
                self.channel,
                now,
                msg.agent,
                msg.role,
                msg.reply_to,
                msg.text,
                bytes
            ],
        )?;
        msg.id = db.last_insert_rowid();
        msg.at = stamp(now);
        db.execute(
            "DELETE FROM messages WHERE id IN (
            SELECT id FROM (
                SELECT id, row_number() OVER (ORDER BY id DESC) n,
                       sum(bytes) OVER (ORDER BY id DESC) size
                FROM messages WHERE folder=?1 AND channel=?2
            ) WHERE n > ?3 OR size > ?4
        )",
            params![self.folder, self.channel, KEEP, CHANNEL_BYTES],
        )?;
        Ok(msg)
    }

    // since reads forwards for agents. The desktop can page backwards with
    // before. Both directions return messages in chronological order.
    pub(super) fn read(
        &self,
        db: &Connection,
        since: Option<i64>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Page, AppError> {
        let (op, order, cursor) = match since {
            Some(id) => (">", "ASC", id),
            None => ("<", "DESC", before.unwrap_or(i64::MAX)),
        };
        let mut stmt = db.prepare(&format!(
            "SELECT id,created,agent,role,reply_to,body FROM messages
             WHERE folder=?1 AND channel=?2 AND id {op} ?3 ORDER BY id {order} LIMIT ?4"
        ))?;
        let rows = stmt.query_map(
            params![self.folder, self.channel, cursor, limit + 1],
            |row| {
                Ok(Message {
                    id: row.get(0)?,
                    at: stamp(row.get(1)?),
                    agent: row.get(2)?,
                    role: row.get(3)?,
                    reply_to: row.get(4)?,
                    text: row.get(5)?,
                })
            },
        )?;
        let mut messages = Vec::new();
        let mut bytes = 0;
        let mut extra = false;
        for row in rows {
            let msg = row?;
            bytes += msg.text.len();
            if messages.len() == limit || bytes > READ_BYTES {
                extra = true;
                break;
            }
            messages.push(msg);
        }
        if since.is_none() {
            messages.reverse();
        }
        // IDs are globally monotonic, including after a clear. A cursor must
        // never go backwards when its message has been deleted or expired.
        let next = messages.last().map(|m| m.id).or(since).unwrap_or(0);
        Ok(Page {
            messages,
            next,
            more: since.is_some() && extra,
            has_older: since.is_none() && extra,
        })
    }

    pub(super) fn delete(
        &self,
        db: &Connection,
        id: Option<i64>,
        through: i64,
    ) -> Result<usize, AppError> {
        // Keep posts that arrived after the user opened the confirmation.
        Ok(db.execute("DELETE FROM messages WHERE folder=?1 AND channel=?2 AND id<=?3 AND (?4 IS NULL OR id=?4)",
            params![self.folder,self.channel,through,id])?)
    }
}
