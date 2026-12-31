use actix_web::{HttpRequest, HttpResponse, Responder, post, web};

use crate::{
    auth::{AuthenticatedUser, session_hash},
    models::{
        DeviceDeletePayload, DeviceRefreshPayload, DeviceRegisterPayload, ErrorResponse,
        StatusResponse,
    },
    notifications::DeviceTokenKind,
    state::AppState,
};

fn normalize_platform(raw: &str) -> Option<String> {
    let p = raw.trim().to_lowercase();
    match p.as_str() {
        "ios" | "android" | "web" => Some(p),
        _ => None,
    }
}

/// Identifier kind sent by the client; absent means a classic FCM
/// registration token (legacy clients predate the kind field).
fn normalize_token_kind(raw: Option<&str>) -> Option<DeviceTokenKind> {
    match raw {
        None => Some(DeviceTokenKind::Token),
        Some(raw) => DeviceTokenKind::parse(raw),
    }
}

fn db_error() -> HttpResponse {
    HttpResponse::InternalServerError().json(ErrorResponse {
        error: "db_error".into(),
        details: None,
    })
}

fn binding_error() -> HttpResponse {
    HttpResponse::BadRequest().json(ErrorResponse {
        error: "invalid_web_binding".into(),
        details: None,
    })
}

fn validate_binding(
    state: &AppState,
    platform: &str,
    binding: Option<uuid::Uuid>,
) -> Result<(), HttpResponse> {
    let Some(binding) = binding else {
        return Ok(());
    };
    if platform != "web"
        || binding.get_version() != Some(uuid::Version::Random)
        || binding.get_variant() != uuid::Variant::RFC4122
    {
        return Err(binding_error());
    }
    if !state.notifications.web_push_available() {
        return Err(HttpResponse::ServiceUnavailable().json(ErrorResponse {
            error: "web_push_unavailable".into(),
            details: None,
        }));
    }
    Ok(())
}

// A binding is opt-in. Avoid downgrading an enrolled browser to the legacy
// notification path if an old tab sends a registration without the binding.
struct DeviceWrite<'a> {
    token: &'a str,
    kind: DeviceTokenKind,
    platform: &'a str,
    locale: Option<&'a str>,
    app_version: Option<&'a str>,
    binding: Option<uuid::Uuid>,
}

async fn save_device(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    req: &HttpRequest,
    user: &AuthenticatedUser,
    device: DeviceWrite<'_>,
    status: &str,
) -> HttpResponse {
    let session = if device.binding.is_some() {
        match session_hash(req) {
            Ok(value) => Some(value),
            Err(resp) => return resp,
        }
    } else {
        None
    };
    let res = sqlx::query(
        "INSERT INTO user_devices (user_id,fcm_token_ciphertext,fcm_token_lookup_hash,token_kind,platform,
            locale,app_version,created_at,last_seen,disabled_at,web_binding,web_session_hash,web_session_version,web_session_expires_at)
         VALUES ($1,fiestaaa_encrypt_text($2),fiestaaa_lookup_text($2),$3,$4,$5,$6,NOW(),NOW(),NULL,$7,$8,$9,to_timestamp($10))
         ON CONFLICT (fcm_token_lookup_hash)
         DO UPDATE SET token_kind=EXCLUDED.token_kind, platform=EXCLUDED.platform,locale=EXCLUDED.locale,
             app_version=EXCLUDED.app_version,last_seen=NOW(),disabled_at=NULL,web_binding=EXCLUDED.web_binding,
             web_session_hash=EXCLUDED.web_session_hash,web_session_version=EXCLUDED.web_session_version,
             web_session_expires_at=EXCLUDED.web_session_expires_at
         WHERE user_devices.user_id=EXCLUDED.user_id AND
             (user_devices.web_binding IS NULL OR (EXCLUDED.web_binding IS NOT NULL AND
                (user_devices.web_binding<>EXCLUDED.web_binding OR user_devices.web_session_hash=EXCLUDED.web_session_hash)))")
        .bind(user.id)
        .bind(device.token)
        .bind(device.kind.as_str())
        .bind(device.platform)
        .bind(device.locale)
        .bind(device.app_version)
        .bind(device.binding)
        .bind(session)
        .bind(device.binding.map(|_|user.session_version))
        .bind(device.binding.map(|_|user.exp as f64))
        .execute(&mut *tx).await;
    match res {
        Ok(result) if result.rows_affected() == 0 => {
            HttpResponse::Forbidden().json(ErrorResponse {
                error: "token_belongs_to_another_user".into(),
                details: None,
            })
        }
        Ok(_) => match tx.commit().await {
            Ok(()) => HttpResponse::Ok().json(StatusResponse {
                status: status.into(),
            }),
            Err(_) => db_error(),
        },
        Err(_) => db_error(),
    }
}

#[utoipa::path(
    post,
    path = "/me/devices",
    tag = "notifications",
    request_body = DeviceRegisterPayload,
    responses(
        (status = 200, description = "Token saved", body = StatusResponse),
        (status = 400, description = "Invalid payload", body = ErrorResponse),
        (status = 401, description = "Authentication required", body = ErrorResponse),
        (status = 403, description = "Device or session binding conflict", body = ErrorResponse),
        (status = 503, description = "Web push v1 unavailable", body = ErrorResponse),
        (status = 500, description = "Database error", body = ErrorResponse)
    )
)]
#[post("/me/devices")]
pub async fn register_device(
    state: web::Data<AppState>,
    req: HttpRequest,
    user: AuthenticatedUser,
    payload: web::Json<DeviceRegisterPayload>,
) -> impl Responder {
    let payload = payload.into_inner();
    let token = payload.token.trim();
    if token.is_empty() {
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_token".into(),
            details: Some("token requis".into()),
        });
    }

    let Some(platform) = normalize_platform(&payload.platform) else {
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_platform".into(),
            details: Some("platform doit être ios, android ou web".into()),
        });
    };

    let Some(token_kind) = normalize_token_kind(payload.kind.as_deref()) else {
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_token_kind".into(),
            details: Some("kind doit être token ou fid".into()),
        });
    };

    if let Err(resp) = validate_binding(&state, &platform, payload.web_binding) {
        return resp;
    }
    let tx = match state.db.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_error(),
    };
    save_device(
        tx,
        &req,
        &user,
        DeviceWrite {
            token,
            kind: token_kind,
            platform: &platform,
            locale: payload.locale.as_deref(),
            app_version: payload.app_version.as_deref(),
            binding: payload.web_binding,
        },
        "saved",
    )
    .await
}

#[utoipa::path(
    post,
    path = "/me/devices/refresh",
    tag = "notifications",
    request_body = DeviceRefreshPayload,
    responses(
        (status = 200, description = "Token refreshed", body = StatusResponse),
        (status = 400, description = "Invalid payload", body = ErrorResponse),
        (status = 401, description = "Authentication required", body = ErrorResponse),
        (status = 403, description = "Device or session binding conflict", body = ErrorResponse),
        (status = 503, description = "Web push v1 unavailable", body = ErrorResponse),
        (status = 500, description = "Database error", body = ErrorResponse)
    )
)]
#[post("/me/devices/refresh")]
pub async fn refresh_device(
    state: web::Data<AppState>,
    req: HttpRequest,
    user: AuthenticatedUser,
    payload: web::Json<DeviceRefreshPayload>,
) -> impl Responder {
    let payload = payload.into_inner();
    let old_token = payload.old_token.trim();
    let new_token = payload.new_token.trim();
    if new_token.is_empty() {
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_token".into(),
            details: Some("new_token requis".into()),
        });
    }

    let Some(token_kind) = normalize_token_kind(payload.kind.as_deref()) else {
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_token_kind".into(),
            details: Some("kind doit être token ou fid".into()),
        });
    };

    let mut tx = match state.db.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_error(),
    };
    // Check the previous subscription under lock before switching identifiers.
    let old = if old_token.is_empty() {
        None
    } else {
        match sqlx::query_as::<_, (String, Option<uuid::Uuid>, Option<String>)>(
            "SELECT platform,web_binding,web_session_hash FROM user_devices
             WHERE user_id=$1 AND fiestaaa_lookup_matches(fcm_token_lookup_hash,$2) FOR UPDATE",
        )
        .bind(user.id)
        .bind(old_token)
        .fetch_optional(&mut *tx)
        .await
        {
            Ok(row) => row,
            Err(_) => return db_error(),
        }
    };
    if let Some((_, Some(binding), hash)) = &old
        && (Some(*binding) != payload.web_binding || session_hash(&req).ok() != *hash)
    {
        return binding_error();
    }
    let platform = match payload.platform.as_deref() {
        Some(raw) => match normalize_platform(raw) {
            Some(p) => Some(p),
            None => {
                let _ = tx.rollback().await;
                return HttpResponse::BadRequest().json(ErrorResponse {
                    error: "invalid_platform".into(),
                    details: Some("platform doit être ios, android ou web".into()),
                });
            }
        },
        None => None,
    };

    let final_platform = platform
        .as_deref()
        .or_else(|| old.as_ref().map(|r| r.0.as_str()))
        .unwrap_or("web");
    if let Err(resp) = validate_binding(&state, final_platform, payload.web_binding) {
        return resp;
    }
    if old.is_some() && sqlx::query("UPDATE user_devices SET disabled_at=NOW() WHERE user_id=$1 AND fiestaaa_lookup_matches(fcm_token_lookup_hash,$2)")
        .bind(user.id)
        .bind(old_token)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return db_error();
    }
    save_device(
        tx,
        &req,
        &user,
        DeviceWrite {
            token: new_token,
            kind: token_kind,
            platform: final_platform,
            locale: payload.locale.as_deref(),
            app_version: payload.app_version.as_deref(),
            binding: payload.web_binding,
        },
        "refreshed",
    )
    .await
}

#[utoipa::path(
    post,
    path = "/me/devices/revoke",
    tag = "notifications",
    request_body = DeviceDeletePayload,
    responses(
        (status = 200, description = "Token deleted", body = StatusResponse),
        (status = 401, description = "Authentication required", body = ErrorResponse)
    )
)]
#[post("/me/devices/revoke")]
pub async fn delete_device(
    state: web::Data<AppState>,
    user: AuthenticatedUser,
    payload: web::Json<DeviceDeletePayload>,
) -> impl Responder {
    let token = payload.into_inner().token;

    if sqlx::query(
        "UPDATE user_devices
         SET disabled_at = NOW()
         WHERE user_id = $1
           AND fiestaaa_lookup_matches(fcm_token_lookup_hash, $2)",
    )
    .bind(user.id)
    .bind(token.trim())
    .execute(&state.db)
    .await
    .is_err()
    {
        return db_error();
    }

    HttpResponse::Ok().json(StatusResponse {
        status: "deleted".into(),
    })
}
