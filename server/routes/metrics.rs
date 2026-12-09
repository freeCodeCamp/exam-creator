use axum::{
    Json,
    extract::{Path, Query, State},
};
use futures_util::TryStreamExt;
use http::StatusCode;
use mongodb::bson::doc;
use mongodb::bson::oid::ObjectId;
use serde::{Deserialize, Serialize};
use tracing::instrument;

use crate::{
    database::{database_environment, prisma},
    errors::Error,
    state::ServerState,
};

#[derive(Serialize)]
pub struct GetExamMetrics {
    exam: prisma::ExamCreatorExam,
    #[serde(rename = "numberOfAttempts")]
    number_of_attempts: u64,
}

/// Get all exams, and return which database environments they are already deployed to.
///
/// The `questionSets` field is removed as not needed, but added in the typing for serialization
#[instrument(skip_all, err(Debug))]
pub async fn get_exams_metrics(
    user: prisma::ExamCreatorUser,
    State(state): State<ServerState>,
) -> Result<Json<Vec<GetExamMetrics>>, Error> {
    let database = database_environment(&state, &user);
    let mut exam_creator_exams_prod = database
        .exam
        .clone_with_type::<mongodb::bson::Document>()
        .find(doc! {})
        .projection(doc! {"questionSets": false})
        .await?;

    let mut exams: Vec<GetExamMetrics> = vec![];

    while let Some(exam) = exam_creator_exams_prod.try_next().await? {
        let exam: prisma::ExamCreatorExam = exam.try_into()?;
        let number_of_attempts = database
            .exam_attempt
            .count_documents(doc! {"examId": &exam.id})
            .await?;

        let get_exam = GetExamMetrics {
            exam,
            number_of_attempts,
        };

        exams.push(get_exam);
    }

    Ok(Json(exams))
}

/// Number of moderated attempts sampled when the client does not request a size
const DEFAULT_SAMPLE_SIZE: u32 = 100;
/// How long a sampled exam metrics response is served from cache
const EXAM_METRICS_CACHE_TTL: std::time::Duration = std::time::Duration::from_hours(2);

#[serde_with::serde_as]
#[derive(Debug, Clone, Serialize)]
pub struct GetExamMetricsById {
    exam: prisma::ExamEnvironmentExam,
    attempts: Vec<prisma::ExamEnvironmentExamAttempt>,
    generations: Vec<prisma::ExamEnvironmentGeneratedExam>,
    /// Number of attempts sampled
    #[serde(rename = "sampleSize")]
    sample_size: u32,
    /// Total number of moderated attempts for the exam (max sample size)
    #[serde(rename = "totalAttempts")]
    total_attempts: u64,
    /// Database the sample was taken from, so staging and production do not share cache entries
    #[serde(skip)]
    database_environment: prisma::ExamCreatorDatabaseEnvironment,
    /// When the cache for this sampled data expires
    #[serde(rename = "expireAt")]
    #[serde_as(as = "bson::serde_helpers::datetime::AsRfc3339String")]
    expire_at: mongodb::bson::DateTime,
}

#[derive(Deserialize)]
pub struct GetExamMetricsByIdQuery {
    #[serde(rename = "sampleSize")]
    sample_size: Option<u32>,
}

#[instrument(skip_all, err(Debug))]
pub async fn get_exam_metrics_by_exam_id(
    user: prisma::ExamCreatorUser,
    State(state): State<ServerState>,
    Path(exam_id): Path<ObjectId>,
    Query(params): Query<GetExamMetricsByIdQuery>,
) -> Result<Json<GetExamMetricsById>, Error> {
    if params.sample_size == Some(0) {
        return Err(Error::Server(
            StatusCode::BAD_REQUEST,
            "sampleSize must be at least 1".to_string(),
        ));
    }

    let db_env = user.settings.database_environment.clone();
    let is_cache_entry =
        |c: &GetExamMetricsById| c.exam.id == exam_id && c.database_environment == db_env;

    {
        let mut cache = state.exam_metrics_by_id_cache.lock().unwrap();
        if let Some(cached_response) = cache.iter().find(|c| is_cache_entry(c)) {
            if cached_response.expire_at < mongodb::bson::DateTime::now() {
                // Remove expired cached response
                cache.retain(|c| !is_cache_entry(c));
            } else if params
                .sample_size
                .is_none_or(|size| size == cached_response.sample_size)
            {
                sentry::metrics::counter("cache.access", 1)
                    .attribute("cache", "exam_metrics_by_id")
                    .attribute("outcome", "hit")
                    .capture();
                return Ok(Json(cached_response.clone()));
            }
        }
    }

    sentry::metrics::counter("cache.access", 1)
        .attribute("cache", "exam_metrics_by_id")
        .attribute("outcome", "miss")
        .capture();

    let database = database_environment(&state, &user);
    let exam = database
        .exam
        .find_one(doc! { "_id": exam_id })
        .await?
        .ok_or(Error::Server(
            StatusCode::BAD_REQUEST,
            format!("exam non-existent: {exam_id}"),
        ))?;

    let moderated_attempts_filter = doc! {
        "examId": exam_id,
        "$and": [
            {"examModerationId": { "$exists": true }},
            {"examModerationId": { "$ne": null}}
        ]
    };

    let total_attempts = database
        .exam_attempt
        .count_documents(moderated_attempts_filter.clone())
        .await?;

    let sample_size = params.sample_size.unwrap_or(DEFAULT_SAMPLE_SIZE);
    if u64::from(sample_size) > total_attempts {
        return Err(Error::Server(
            StatusCode::BAD_REQUEST,
            format!("sampleSize {sample_size} exceeds total moderated attempts {total_attempts}"),
        ));
    }

    // `$sample` rejects a size of 0, which happens when the exam has no moderated attempts
    let attempts_sample: Vec<prisma::ExamEnvironmentExamAttempt> = if sample_size == 0 {
        vec![]
    } else {
        database
            .exam_attempt
            .aggregate(vec![
                doc! {
                    "$match": moderated_attempts_filter
                },
                doc! {
                    "$sample": { "size": sample_size }
                },
            ])
            .with_type::<prisma::ExamEnvironmentExamAttempt>()
            .await?
            .try_collect()
            .await?
    };

    let mut generations: Vec<prisma::ExamEnvironmentGeneratedExam> = vec![];

    for attempt in &attempts_sample {
        if generations
            .iter()
            .any(|g| g.id == attempt.generated_exam_id)
        {
            continue;
        }

        let generation: prisma::ExamEnvironmentGeneratedExam = database
            .generated_exam
            .find_one(doc! { "_id": &attempt.generated_exam_id })
            .await?
            .ok_or(Error::Server(
                StatusCode::BAD_REQUEST,
                format!(
                    "generated exam non-existent: {}",
                    &attempt.generated_exam_id
                ),
            ))?;
        generations.push(generation);
    }

    let response = GetExamMetricsById {
        exam,
        attempts: attempts_sample,
        generations,
        sample_size,
        total_attempts,
        database_environment: db_env.clone(),
        expire_at: mongodb::bson::DateTime::from_system_time(
            std::time::SystemTime::now() + EXAM_METRICS_CACHE_TTL,
        ),
    };

    {
        let mut cache = state.exam_metrics_by_id_cache.lock().unwrap();
        // Replace any entry for a different sample size, keeping one sample per exam per database
        cache.retain(|c| !is_cache_entry(c));
        cache.push(response.clone());
    }

    Ok(Json(response))
}

#[serde_with::serde_as]
#[derive(Serialize, Deserialize, Clone)]
pub struct GetAttemptsMetrics {
    #[serde(rename = "examId")]
    exam_id: ObjectId,
    #[serde(rename = "startTime")]
    #[serde_as(as = "bson::serde_helpers::datetime::AsRfc3339String")]
    start_time: mongodb::bson::DateTime,
}

impl TryFrom<bson::Document> for GetAttemptsMetrics {
    type Error = crate::errors::Error;
    fn try_from(value: bson::Document) -> Result<Self, Self::Error> {
        let exam_id = value.get_object_id("examId")?;
        let start_time = value.get_datetime("startTime")?;
        Ok(GetAttemptsMetrics {
            exam_id,
            start_time: start_time.clone(),
        })
    }
}

/// Get all attempts, and return `examId` and `startTime`.
#[instrument(skip_all, err(Debug))]
pub async fn get_attempts_metrics(
    user: prisma::ExamCreatorUser,
    State(state): State<ServerState>,
) -> Result<Json<Vec<GetAttemptsMetrics>>, Error> {
    {
        let mut cache = state.attempt_metrics_cache.lock().unwrap();
        if cache.expire_at < std::time::SystemTime::now() {
            // Remove expired cached response
            cache.data.clear();
        } else {
            if !cache.data.is_empty() {
                tracing::debug!(len = cache.data.len(), "using cache");
                sentry::metrics::counter("cache.access", 1)
                    .attribute("cache", "attempt_metrics")
                    .attribute("outcome", "hit")
                    .capture();
                return Ok(Json(cache.data.clone()));
            }
        }
    }

    sentry::metrics::counter("cache.access", 1)
        .attribute("cache", "attempt_metrics")
        .attribute("outcome", "miss")
        .capture();

    let database = database_environment(&state, &user);

    let mut attempts = database
        .exam_attempt
        .clone_with_type::<mongodb::bson::Document>()
        .find(doc! {})
        .projection(doc! {"startTime": true, "examId": true})
        .await?;

    let mut attempts_metrics: Vec<GetAttemptsMetrics> = vec![];

    while let Some(attempt) = attempts.try_next().await? {
        let attempt = attempt.try_into()?;
        attempts_metrics.push(attempt);
    }

    {
        let mut cache = state.attempt_metrics_cache.lock().unwrap();
        cache.data = attempts_metrics.clone();
    }

    Ok(Json(attempts_metrics))
}
