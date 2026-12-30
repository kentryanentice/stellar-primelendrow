//! Launch the fixed private Cloud Run Job. No applicant data, commands or
//! overrides are sent to Google. PostgreSQL holds the authenticated work.
use super::*;
use reqwest::Client;
use sqlx::PgPool;
use std::{process::Stdio, time::Duration};
use tokio::process::Command;

const TOKEN: &str =
    "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token";
const RUN: &str = "https://run.googleapis.com";

fn resource(name: Option<&str>, hosted: bool) -> Result<Option<&str>, &'static str> {
    let Some(name) = name else {
        return if hosted {
            Err("Set CREDIT_IDENTITY_JOB to the full Cloud Run job resource name")
        } else {
            Ok(None)
        };
    };
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 63
            && !s.starts_with('-')
            && !s.ends_with('-')
            && s.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    };
    match name.split('/').collect::<Vec<_>>().as_slice() {
        ["projects", project, "locations", region, "jobs", job]
            if valid(project) && valid(region) && valid(job) =>
        {
            Ok(Some(name))
        }
        _ => Err("Expected CREDIT_IDENTITY_JOB=projects/PROJECT/locations/REGION/jobs/JOB"),
    }
}

pub(super) fn configured() -> Result<Option<String>, &'static str> {
    let job = env::var("CREDIT_IDENTITY_JOB").ok();
    resource(job.as_deref(), env::var_os("K_SERVICE").is_some()).map(|v| v.map(str::to_owned))
}

// A job may start before /submit commits. Hold a shared transaction lock
// through dispatch and commit. The signer's exclusive lock is taken in a
// separate statement before its READ COMMITTED query for work.
pub(crate) async fn handoff(
    tx: &mut Transaction<'_, Postgres>,
    pinned: &str,
    launch: impl Future<Output = Result<(), E>>,
) -> Result<(), E> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
        .bind(pinned)
        .execute(&mut **tx)
        .await
        .map_err(db)?;
    launch.await?;
    if configured().map_err(|_| UNAVAILABLE)?.is_none() {
        // PostgreSQL only delivers NOTIFY after commit. No user data in the payload.
        sqlx::query("NOTIFY plr_identity_ready")
            .execute(&mut **tx)
            .await
            .map_err(db)?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
}

#[derive(Deserialize)]
struct Operation {
    name: String,
    error: Option<serde_json::Value>,
}

fn client() -> Result<Client, E> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| UNAVAILABLE)
}

/// On Cloud Run, the token of the API's own service account.
async fn metadata_token(token_uri: &str) -> Result<String, E> {
    let metadata = client()?
        .get(token_uri)
        .header("Metadata-Flavor", "Google")
        .send()
        .await
        .map_err(|_| UNAVAILABLE)?;
    if !metadata.status().is_success() {
        return Err(UNAVAILABLE);
    }
    let token = metadata.json::<Token>().await.map_err(|_| UNAVAILABLE)?;
    Ok(token.access_token)
}

/// Anywhere else, the token of whoever is signed in to gcloud. That is how a
/// developer's own computer starts the hosted signer.
async fn gcloud_token(mut gcloud: Command) -> Result<String, E> {
    let output = gcloud
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|_| UNAVAILABLE)?;
    if !output.status.success() {
        return Err(UNAVAILABLE);
    }
    let token = String::from_utf8(output.stdout).map_err(|_| UNAVAILABLE)?;
    Ok(token.trim().to_owned())
}

async fn start(token: &str, run_origin: &str, job: &str) -> Result<(), E> {
    if token.is_empty() {
        return Err(UNAVAILABLE);
    }
    let response = client()?
        .post(format!("{run_origin}/v2/{job}:run"))
        .bearer_auth(token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .map_err(|_| UNAVAILABLE)?;
    if !response.status().is_success() {
        tracing::warn!(status = %response.status(), "Cloud Run rejected registry job launch");
        return Err(UNAVAILABLE);
    }
    let operation = response
        .json::<Operation>()
        .await
        .map_err(|_| UNAVAILABLE)?;
    if operation.name.is_empty() || operation.error.is_some() {
        return Err(UNAVAILABLE);
    }
    Ok(())
}

pub(crate) async fn launch() -> Result<(), E> {
    let Some(job) = configured().map_err(|_| UNAVAILABLE)? else {
        return Ok(()); // A local signer hears the transactional notification.
    };
    let started = async {
        let token = if env::var_os("K_SERVICE").is_some() {
            metadata_token(TOKEN).await?
        } else {
            let mut gcloud = Command::new("gcloud");
            gcloud.args(["auth", "print-access-token"]);
            gcloud_token(gcloud).await?
        };
        start(&token, RUN, &job).await
    };
    if !matches!(tokio::time::timeout(Duration::from_secs(7), started).await, Ok(Ok(()))) {
        tracing::warn!("Registry job launch unavailable");
        return Err(UNAVAILABLE);
    }
    Ok(())
}

/// An accepted launch can still fail, and a signer can stop halfway. Without
/// this check their work waits until another member submits.
pub(crate) fn spawn_recovery(pool: PgPool) {
    let Some(policy) = crate::api::kyc::scan::enrollment_policy() else {
        return;
    };
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        // An idle Cloud Run instance gets no CPU. Don't make up for lost checks.
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            // Already logged. The work stays in the queue for the next check.
            let _ = resume(&pool, &policy.contract, launch()).await;
        }
    });
}

/// Close what can no longer be signed, then start the signer for work nobody
/// has touched for a minute. Never signs, sends or confirms anything itself.
pub(crate) async fn resume(
    pool: &PgPool,
    pinned: &str,
    launch: impl Future<Output = Result<(), E>>,
) -> Result<(), E> {
    let now = chrono::Utc::now().timestamp();
    // Nothing is sent before a signed envelope is stored, and only a queued
    // job can store one. The member can verify again right away.
    let closed = sqlx::query(
        "UPDATE public.identity_registry_jobs SET state='failed'
         WHERE state='queued' AND valid_until<=$1",
    )
    .bind(now)
    .execute(pool)
    .await
    .map_err(db)?
    .rows_affected();
    if closed > 0 {
        tracing::warn!(closed, "Registrations were never signed. Check the registry signer.");
    }
    // Marking the work in the same statement keeps other API instances from
    // starting the signer too. The older a transaction, the longer the wait
    // between lookups, up to an hour.
    let due = sqlx::query(
        "UPDATE public.identity_registry_jobs SET retry_at=$2
         WHERE state IN ('queued','prepared') AND contract_id=$1
           AND greatest(verified_at,retry_at)<=$2-greatest(50,least(($2-valid_until)/2,3600))",
    )
    .bind(pinned)
    .bind(now)
    .execute(pool)
    .await
    .map_err(db)?
    .rows_affected();
    if due == 0 {
        return Ok(());
    }
    tracing::info!(due, "Starting the registry signer for waiting registrations");
    let mut tx = pool.begin().await.map_err(db)?;
    handoff(&mut tx, pinned, launch).await?;
    tx.commit().await.map_err(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "uses a disposable loopback HTTP server in check_integration.sh"]
    async fn cloud_run_dispatch_regression() {
        use axum::{
            Json, Router,
            http::HeaderMap,
            response::Redirect,
            routing::{get, post},
        };
        use serde_json::{Value, json};
        let app = Router::new()
            .route(
                "/token",
                get(|h: HeaderMap| async move {
                    assert_eq!(h["Metadata-Flavor"], "Google");
                    assert!(!h.contains_key("authorization"));
                    Json(json!({"access_token":"fake-access-token"}))
                }),
            )
            .route(
                "/v2/projects/p/locations/r/jobs/identity:run",
                post(|h: HeaderMap, Json(body): Json<Value>| async move {
                    assert_eq!(h["authorization"], "Bearer fake-access-token");
                    assert_eq!(body, json!({}));
                    Json(json!({"name":"operations/job", "done":false}))
                }),
            )
            .route(
                "/v2/failed:run",
                post(|| async { Json(json!({"name":"operations/job", "error":{"code":7}})) }),
            )
            .route(
                "/v2/redirect:run",
                post(|| async {
                    Redirect::temporary("/v2/projects/p/locations/r/jobs/identity:run")
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = metadata_token(&format!("{base}/token")).await.unwrap();
        let job = "projects/p/locations/r/jobs/identity";
        start(&token, &base, job).await.unwrap();
        for bad in ["missing", "failed", "redirect"] {
            assert_eq!(start(&token, &base, bad).await, Err(UNAVAILABLE));
        }
        assert_eq!(start("", &base, job).await, Err(UNAVAILABLE));
        assert_eq!(metadata_token(&base).await, Err(UNAVAILABLE));

        // A developer's computer: the same launch with the token gcloud prints.
        let gcloud = |script: &str| {
            let mut shell = Command::new("sh");
            shell.args(["-c", script]);
            gcloud_token(shell)
        };
        let own = gcloud("echo fake-access-token; echo ignored >&2").await.unwrap();
        start(&own, &base, job).await.unwrap();
        assert_eq!(gcloud("echo fake-access-token; exit 1").await, Err(UNAVAILABLE));
        assert_eq!(gcloud_token(Command::new("no-such-gcloud")).await, Err(UNAVAILABLE));
        server.abort();
    }

    #[test]
    fn cloud_run_requires_a_fixed_job_name() {
        let job = "projects/primelendrow/locations/asia-southeast1/jobs/plr-identity";
        assert_eq!(resource(Some(job), true), Ok(Some(job)));
        assert_eq!(resource(None, false), Ok(None));
        assert!(resource(None, true).is_err());
        for bad in [
            "",
            "https://example.com",
            "../any",
            "projects/a/locations/b/jobs/",
            "projects/a/locations/b/jobs/x?override=y",
            "projects/a/locations/b/services/x",
            "projects/a/locations/b/jobs/../other",
        ] {
            assert!(resource(Some(bad), true).is_err());
        }
    }
}
