#[cfg(test)]
mod tests;

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use cyper::Client;
use frankenstein::{
    AsyncTelegramApi,
    input_file::FileUpload,
    methods::{GetStickerSetParams, GetUpdatesParams, SendStickerParams},
    response::{ErrorResponse, MethodResponse},
    types::ReplyParameters,
    updates::UpdateContent,
};
use rand::{rng, seq::IndexedRandom};

const POLL_TIMEOUT: u32 = 30;

struct Bot {
    api_url: String,
    client: Client,
    timeout: Duration,
}

// Frankenstein's StickerSet still requires the removed contains_masks field.
#[derive(serde::Deserialize)]
struct StickerSet {
    stickers: Vec<Sticker>,
}

#[derive(serde::Deserialize)]
struct Sticker {
    file_id: String,
}

impl Bot {
    async fn load_stickers(&self, name: &str) -> Result<Vec<Sticker>, Error> {
        let params = GetStickerSetParams::builder().name(name).build();
        let response: MethodResponse<StickerSet> =
            self.request("getStickerSet", Some(params)).await?;
        Ok(response.result.stickers)
    }
}

enum Error {
    Client(cyper::Error),
    Api(ErrorResponse),
}

impl std::fmt::Debug for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // The request URL contains the bot token.
            Self::Client(cyper::Error::InvalidUrl(_)) => f.write_str("invalid Telegram API URL"),
            Self::Client(error) => error.fmt(f),
            Self::Api(error) => {
                write!(f, "Telegram error {}", error.error_code)?;
                if let Some(delay) = error.parameters.and_then(|params| params.retry_after) {
                    let reported = error
                        .description
                        .rsplit_once("retry after ")
                        .and_then(|(_, text)| text.split_whitespace().next())
                        .and_then(|seconds| seconds.parse::<u16>().ok());
                    if reported != Some(delay) {
                        write!(f, " (retry after {delay}s)")?;
                    }
                }
                write!(f, ": {}", error.description)
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Client(error) => Some(error),
            Self::Api(_) => None,
        }
    }
}

impl From<cyper::Error> for Error {
    fn from(error: cyper::Error) -> Self {
        Self::Client(error)
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Response<T> {
    Error(ErrorResponse),
    Success(T),
}

impl AsyncTelegramApi for Bot {
    type Error = Error;

    async fn request<Params, Output>(
        &self,
        method: &str,
        params: Option<Params>,
    ) -> Result<Output, Self::Error>
    where
        Params: serde::ser::Serialize + std::fmt::Debug + std::marker::Send,
        Output: serde::de::DeserializeOwned,
    {
        let url = format!("{}/{method}", self.api_url);
        let mut req = self
            .client
            .post(url)?
            .header("Content-Type", "application/json")?;
        if let Some(param) = params {
            req = req.json(&param)?;
        }
        // Cover both the response headers and the full body.
        compio::time::timeout(self.timeout, async {
            match req.send().await?.json::<Response<Output>>().await? {
                Response::Success(output) => Ok(output),
                Response::Error(error) => Err(Error::Api(error)),
            }
        })
        .await
        .map_err(|_| cyper::Error::Timeout)?
    }

    async fn request_with_form_data<Params, Output>(
        &self,
        _: &str,
        _: Params,
        _: Vec<(&str, std::path::PathBuf)>,
    ) -> Result<Output, Self::Error>
    where
        Params: serde::ser::Serialize + std::fmt::Debug + std::marker::Send,
        Output: serde::de::DeserializeOwned,
    {
        todo!("Not supported nor used")
    }
}

fn poll_delay(error: &Error) -> Duration {
    let retry_after = match error {
        Error::Api(error) => error.parameters.as_ref().and_then(|p| p.retry_after),
        Error::Client(_) => None,
    };
    Duration::from_secs(retry_after.map_or(1, u64::from).max(1))
}

fn curr_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("Bruh what year is it")
        .as_secs()
}

#[compio::main]
async fn main() {
    let api_token =
        std::env::var("BOT_TOKEN").expect("Failed to load bot token. Set BOT_TOKEN env var");

    let root_store = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let client = Client::builder()
        .use_rustls(Arc::new(
            rustls::ClientConfig::builder()
                .with_root_certificates(root_store)
                .with_no_client_auth(),
        ))
        .build();
    let bot = Bot {
        api_url: format!("https://api.telegram.org/bot{}", api_token),
        client,
        // Allow extra time after Telegram's long poll ends.
        timeout: Duration::from_secs(u64::from(POLL_TIMEOUT) + 15),
    };

    // Get the sticker set
    let sticker_set_name = "qrb_by_fStikBot";
    let stickers = match bot.load_stickers(sticker_set_name).await {
        Ok(stickers) => stickers,
        Err(e) => {
            eprintln!("Failed to get sticker set: {:?}", e);
            return;
        }
    };

    if stickers.is_empty() {
        eprintln!("Sticker set '{sticker_set_name}' is empty");
        return;
    }
    eprintln!(
        "Loaded {} stickers from set '{}'",
        stickers.len(),
        sticker_set_name
    );

    // Start polling for updates
    let mut offset: Option<i64> = None;
    let mut rng = rng();

    loop {
        let params = GetUpdatesParams::builder().timeout(POLL_TIMEOUT);
        let params = if let Some(offset) = offset {
            params.offset(offset).build()
        } else {
            params.build()
        };

        let updates = match bot.get_updates(&params).await {
            Ok(response) => response.result,
            Err(e) => {
                eprintln!("Failed to get updates: {:?}", e);
                compio::time::sleep(poll_delay(&e)).await;
                continue;
            }
        };

        for update in updates {
            offset = Some(update.update_id as i64 + 1);

            let UpdateContent::Message(message) = update.content else {
                continue;
            };

            let Some(mut text) = message.text else {
                eprintln!("No text in the message, skip");
                continue;
            };

            if message.date.abs_diff(curr_time()) >= 60 {
                eprintln!("Recevied stale message, skip");
                continue;
            }

            text.make_ascii_lowercase();

            // Check if message contains keywords
            if text.contains("qrb") || text.contains("去日本") {
                // Select a random sticker
                let sticker = stickers
                    .choose(&mut rng)
                    .expect("The sticker set was checked at startup");

                // Send the sticker
                let send_params = SendStickerParams::builder()
                    .chat_id(message.chat.id)
                    .reply_parameters(
                        ReplyParameters::builder()
                            .message_id(message.message_id)
                            .allow_sending_without_reply(true)
                            .build(),
                    )
                    .sticker(FileUpload::String(sticker.file_id.clone()))
                    .build();

                if let Err(e) = bot.send_sticker(&send_params).await {
                    eprintln!("Failed to send sticker: {:?}", e);
                } else {
                    eprintln!(
                        "Sent sticker to chat {} in reply to #{}",
                        message.chat.id, message.message_id
                    );
                }
            }
        }
    }
}
