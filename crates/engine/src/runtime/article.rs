//! Selection downloads the article body without implicitly queueing attachments.

use super::{Event, Worker};
use nntp::ArticleRef;

mod cache;

const ARTICLE_CAP: usize = 4 * 1024 * 1024;
const BINARY_MEMORY: usize = 512;
const BINARY_NOTICE: &str = "This article contains a binary attachment. Its files are listed above; eligible images and videos can be previewed in memory in Gallery.";

/// Encoded attachments (yEnc, uuencode, base64 uuencode) are media payload,
/// not readable text; they are never written to the article cache.
fn is_binary(body: &[u8]) -> bool {
    body.split(|byte| *byte == b'\n').any(|line| {
        line.starts_with(b"=ybegin ")
            || line.starts_with(b"begin-base64 ")
            || (line.starts_with(b"begin ")
                && line
                    .get(6..9)
                    .is_some_and(|mode| mode.iter().all(|byte| (b'0'..=b'7').contains(byte))))
    })
}

impl Worker {
    pub(super) async fn read_article(&mut self, post_id: i64) {
        match self.article_text(post_id).await {
            Ok(Some(text)) => {
                let _ = self.evt.send(Event::ArticleContent {
                    post_id,
                    text,
                    binary: false,
                });
            }
            Ok(None) => {
                let _ = self.evt.send(Event::ArticleContent {
                    post_id,
                    text: BINARY_NOTICE.into(),
                    binary: true,
                });
            }
            Err(error) => {
                let _ = self.evt.send(Event::ArticleReadFailed { post_id, error });
            }
        }
    }

    /// Readable text, or `None` for a binary attachment.
    async fn article_text(&mut self, post_id: i64) -> Result<Option<String>, String> {
        let Some((server, group, post)) = self.find_post(post_id) else {
            return Err("article was not found".into());
        };
        let segments = self.segments_for_key(server.id, &group.name, &post.group_key)?;
        let first = segments
            .iter()
            .min_by_key(|segment| segment.article.unwrap_or(i64::MAX))
            .ok_or("article headers were not found")?;
        let message_id = first.message_id.clone();
        if self
            .binary_articles
            .iter()
            .any(|(id, known)| *id == post_id && *known == message_id)
        {
            return Ok(None);
        }
        if let Some(body) = self.cached_article_body(post_id, &message_id, ARTICLE_CAP) {
            if !is_binary(&body) {
                return Ok(Some(String::from_utf8_lossy(&body).into_owned()));
            }
            // Earlier versions cached encoded attachments on disk.
            self.remove_article_body(post_id, &message_id);
            self.remember_binary_article(post_id, message_id);
            return Ok(None);
        }
        let (_, body) = self
            .body_from_farm_limited(&ArticleRef::MessageId(message_id.clone()), ARTICLE_CAP)
            .await
            .map_err(|err| err.to_string())?;
        if is_binary(&body) {
            self.remember_binary_article(post_id, message_id);
            return Ok(None);
        }
        self.store_article_body(post_id, &message_id, &body)?;
        Ok(Some(String::from_utf8_lossy(&body).into_owned()))
    }

    fn remember_binary_article(&mut self, post_id: i64, message_id: String) {
        // A reused catalog ID must not inherit the previous article's verdict.
        self.binary_articles.retain(|(id, _)| *id != post_id);
        if self.binary_articles.len() >= BINARY_MEMORY {
            self.binary_articles.pop_front();
        }
        self.binary_articles.push_back((post_id, message_id));
    }
}
