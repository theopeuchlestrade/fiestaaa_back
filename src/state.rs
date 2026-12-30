use std::collections::HashSet;

use crate::notifications::NotificationService;
use crate::rate_limit::AuthRateLimiter;
use redis::Client as RedisClient;
use sqlx::{Pool, Postgres};

pub struct AppState {
    pub apple_config: crate::apple::AppleConfig,
    pub db: Pool<Postgres>,
    pub jwt_secret: String,
    pub admin_emails: HashSet<String>,
    pub trust_proxy_headers: bool,
    pub http_client: reqwest::Client,
    pub geocoding_http_client: reqwest::Client,
    pub geocoding_base_url: String,
    pub geocoding_country_codes: Option<String>,
    pub group_links_enabled: bool,
    pub password_link_mail_url: Option<String>,
    pub invitation_email_sender: Option<String>,
    pub invitation_email_api_key: Option<String>,
    pub app_base_url: String,
    pub cors_allowed_origins: HashSet<String>,
    pub avatar_upload_dir: String,
    pub avatar_base_url: String,
    pub redis_client: Option<RedisClient>,
    pub notifications: NotificationService,
    pub fcm_project_id: Option<String>,
    pub google_client_id: Option<String>,
    pub google_android_client_id: Option<String>,
    pub google_ios_client_id: Option<String>,
    pub apple_app_id: Option<String>,
    pub apple_service_id: Option<String>,
    pub google_tokeninfo_url: String,
    pub google_userinfo_url: String,
    pub apple_jwks_url: String,
    pub auth_rate_limiter: AuthRateLimiter,
    pub invitation_rate_limiter: AuthRateLimiter,
    pub metrics_bearer_token: Option<String>,
}

/// Borrow delivery settings without copying the mail credential or exposing it via Debug.
pub(crate) struct PasswordLinkMail<'a> {
    pub endpoint: &'a str,
    pub sender: &'a str,
    pub api_key: &'a str,
}

impl AppState {
    pub(crate) fn password_link_mail(&self) -> Option<PasswordLinkMail<'_>> {
        PasswordLinkMail::configured(
            self.password_link_mail_url.as_deref()?,
            self.invitation_email_sender.as_deref()?,
            self.invitation_email_api_key.as_deref()?,
        )
    }
}

impl<'a> PasswordLinkMail<'a> {
    fn configured(endpoint: &'a str, sender: &'a str, api_key: &'a str) -> Option<Self> {
        if [endpoint, sender, api_key]
            .iter()
            .any(|value| value.trim().is_empty())
        {
            return None;
        }
        Some(Self {
            endpoint,
            sender,
            api_key,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::PasswordLinkMail;
    #[test]
    fn password_link_delivery_requires_all_settings() {
        let endpoint = "https://mail.example.invalid/";
        let sender = "sender@example.invalid";
        let credential = uuid::Uuid::new_v4().to_string();
        assert!(PasswordLinkMail::configured("", sender, &credential).is_none());
        assert!(PasswordLinkMail::configured(endpoint, " ", &credential).is_none());
        assert!(PasswordLinkMail::configured(endpoint, sender, "\t").is_none());
        let mail = PasswordLinkMail::configured(endpoint, sender, &credential).unwrap();
        assert_eq!(mail.endpoint, endpoint);
        assert_eq!(mail.sender, sender);
        assert!(mail.api_key == credential);
    }
}
