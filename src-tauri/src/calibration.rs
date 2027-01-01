//! 保留率校准（Brier Score / RMSE / ECE）与词库健康审计器（Leech 水蛭卡 & 畸高难度词条）
//!
//! 100% 零外部新增依赖：
//! - 按预测保留率 `R` 分桶统计实际回忆率，计算 Brier Score、分桶校准 RMSE、ECE 与 Log-Loss；
//! - 若历史 `ReviewLogEntry` 未记录 `predicted_retrievability`，自动按时间顺序重放 FSRS-5 状态轨迹精确还原 `R(t, S)`；
//! - 识别「水蛭卡（Leech）」、「畸高难度词条」、「低稳态脆弱卡」与「严重逾期卡」，并输出综合健康分（0~100）；
//! - 提供标准化 JSON 与零依赖安全转义 TSV 导出（健康问题清单 TSV + 校准分桶 TSV）。

use crate::fsrs::{apply_fsrs_review_on_date, current_retrievability, FsrsParams};
use crate::models::{
    AppStateData, CardKind, MasteryStatus, MemoryCard, ReviewGrade, ReviewLogEntry,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 保留率校准配置
#[derive(Debug, Clone)]
pub struct CalibrationConfig {
    pub num_bins: usize,
    /// FSRS 官方基准约定：Hard/Good/Easy (grade >= 2) 视为回忆成功，Again (grade == 1) 视为遗忘
    pub hard_counts_as_recall: bool,
    pub deck_id: Option<String>,
    pub params: FsrsParams,
}

impl Default for CalibrationConfig {
    fn default() -> Self {
        Self {
            num_bins: 10,
            hard_counts_as_recall: true,
            deck_id: None,
            params: FsrsParams::default(),
        }
    }
}

/// 单个预测保留率分桶统计
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CalibrationBin {
    pub bin_index: usize,
    pub range_min: f64,
    pub range_max: f64,
    pub count: usize,
    pub mean_predicted: f64,
    pub actual_recall_rate: f64,
    pub calibration_gap: f64, // actual - predicted
    pub brier_component: f64,
}

/// 全局保留率校准报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionCalibrationReport {
    pub total_evaluated_reviews: usize,
    pub initial_reviews_skipped: usize,
    pub replayed_reviews_count: usize,
    pub brier_score: f64,
    pub rmse: f64,
    pub ece: f64,
    pub log_loss: f64,
    pub mean_predicted_retention: f64,
    pub mean_actual_retention: f64,
    pub calibration_bias: f64, // actual - predicted
    pub diagnosis: String,     // "well_calibrated" | "overconfident_model" | "underconfident_model" | "insufficient_data"
    pub bins: Vec<CalibrationBin>,
}

/// 词库健康与水蛭卡审计阈值配置
#[derive(Debug, Clone)]
pub struct HealthAuditConfig {
    pub leech_lapse_threshold: u32,
    pub leech_min_lapses_with_rate: u32,
    pub leech_min_lapse_rate: f64,
    pub high_difficulty_threshold: f64,
    pub fragile_stability_threshold: f64,
    pub severe_overdue_days: i64,
    pub deck_id: Option<String>,
}

impl Default for HealthAuditConfig {
    fn default() -> Self {
        Self {
            leech_lapse_threshold: 5,
            leech_min_lapses_with_rate: 3,
            leech_min_lapse_rate: 0.35,
            high_difficulty_threshold: 8.5,
            fragile_stability_threshold: 3.0,
            severe_overdue_days: 14,
            deck_id: None,
        }
    }
}

/// 单张问题卡片健康诊断条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardHealthIssue {
    pub card_id: String,
    pub deck_id: String,
    pub front: String,
    pub group_name: String,
    pub lapses: u32,
    pub review_count: usize,
    pub lapse_rate: f64,
    pub difficulty: f64,
    pub stability: f64,
    pub overdue_days: i64,
    pub is_leech: bool,
    pub is_high_difficulty: bool,
    pub is_fragile: bool,
    pub is_severely_overdue: bool,
    pub severity_score: f64,
    pub flags: Vec<String>,
    pub recommendation: String,
}

/// 词库健康审计完整报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeckHealthReport {
    pub deck_filter: Option<String>,
    pub generated_date: String,
    pub total_cards: usize,
    pub studied_cards: usize,
    pub leech_count: usize,
    pub high_difficulty_count: usize,
    pub fragile_count: usize,
    pub severely_overdue_count: usize,
    pub leech_ratio: f64,
    pub avg_difficulty: f64,
    pub avg_stability: f64,
    pub health_score: f64,
    pub calibration: RetentionCalibrationReport,
    pub issues: Vec<CardHealthIssue>,
    pub leeches: Vec<CardHealthIssue>,
    pub high_difficulty_cards: Vec<CardHealthIssue>,
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn make_replay_card(card_id: &str, deck_id: &str) -> MemoryCard {
    MemoryCard {
        id: card_id.to_string(),
        deck_id: deck_id.to_string(),
        group_name: String::new(),
        kind: CardKind::Vocab,
        front: String::new(),
        back: String::new(),
        pos: None,
        phonetic: None,
        note: None,
        tags: Vec::new(),
        starred: false,
        status: MasteryStatus::New,
        interval: 0,
        ease_factor: 2.5,
        repetitions: 0,
        next_review: None,
        stability: 0.0,
        difficulty: 0.0,
        elapsed_days: 0,
        scheduled_days: 0,
        retrievability: 1.0,
        lapses: 0,
        last_review: None,
    }
}

/// 按预测保留率分桶计算实际回忆率、Brier Score、分桶 RMSE 与 ECE 偏差
pub fn compute_retention_calibration(
    logs: &[ReviewLogEntry],
    config: &CalibrationConfig,
) -> RetentionCalibrationReport {
    let num_bins = config.num_bins.clamp(2, 20);
    let mut filtered: Vec<(usize, NaiveDate, &ReviewLogEntry)> = logs
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            config
                .deck_id
                .as_deref()
                .map(|d| l.deck_id == d)
                .unwrap_or(true)
        })
        .filter_map(|(idx, l)| {
            NaiveDate::parse_from_str(&l.date, "%Y-%m-%d")
                .ok()
                .map(|d| (idx, d, l))
        })
        .collect();

    // 保持同日原始记录顺序的稳定时间排序
    filtered.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let mut replay_state: HashMap<String, MemoryCard> = HashMap::new();
    let mut observations: Vec<(f64, f64)> = Vec::new();
    let mut initial_skipped = 0usize;
    let mut replayed_count = 0usize;

    for (_, date, entry) in filtered {
        let grade = ReviewGrade::from_u8(entry.grade);
        let outcome = if config.hard_counts_as_recall {
            if entry.grade >= 2 { 1.0 } else { 0.0 }
        } else if entry.grade >= 3 {
            1.0
        } else {
            0.0
        };

        let card_sim = replay_state
            .entry(entry.card_id.clone())
            .or_insert_with(|| make_replay_card(&entry.card_id, &entry.deck_id));

        if let Some(recorded_r) = entry.predicted_retrievability {
            observations.push((recorded_r.clamp(0.0, 1.0), outcome));
        } else if card_sim.stability > 0.0 {
            let (_elapsed, pred_r) = current_retrievability(card_sim, date);
            observations.push((pred_r.clamp(0.0, 1.0), outcome));
            replayed_count += 1;
        } else {
            initial_skipped += 1;
        }

        apply_fsrs_review_on_date(card_sim, grade, date, &config.params);
    }

    let n = observations.len();
    if n == 0 {
        return RetentionCalibrationReport {
            total_evaluated_reviews: 0,
            initial_reviews_skipped: initial_skipped,
            replayed_reviews_count: replayed_count,
            brier_score: 0.0,
            rmse: 0.0,
            ece: 0.0,
            log_loss: 0.0,
            mean_predicted_retention: 0.0,
            mean_actual_retention: 0.0,
            calibration_bias: 0.0,
            diagnosis: "insufficient_data".into(),
            bins: Vec::new(),
        };
    }

    let mut bin_sums: Vec<(usize, f64, f64, f64)> = vec![(0, 0.0, 0.0, 0.0); num_bins];
    let mut brier_sum = 0.0;
    let mut log_loss_sum = 0.0;
    let mut pred_sum = 0.0;
    let mut actual_sum = 0.0;

    for &(pred, actual) in &observations {
        let diff = pred - actual;
        let sq = diff * diff;
        brier_sum += sq;
        pred_sum += pred;
        actual_sum += actual;

        let p_clip = pred.clamp(1e-6, 1.0 - 1e-6);
        log_loss_sum += -(actual * p_clip.ln() + (1.0 - actual) * (1.0 - p_clip).ln());

        let mut b_idx = (pred * num_bins as f64).floor() as usize;
        if b_idx >= num_bins {
            b_idx = num_bins - 1;
        }
        let slot = &mut bin_sums[b_idx];
        slot.0 += 1;
        slot.1 += pred;
        slot.2 += actual;
        slot.3 += sq;
    }

    let n_f = n as f64;
    let brier_score = brier_sum / n_f;
    let log_loss = log_loss_sum / n_f;
    let mean_pred = pred_sum / n_f;
    let mean_actual = actual_sum / n_f;
    let bias = mean_actual - mean_pred;

    let mut weighted_sq_gap = 0.0;
    let mut weighted_abs_gap = 0.0;
    let mut bins = Vec::new();
    let bin_width = 1.0 / num_bins as f64;

    for (idx, (cnt, p_s, a_s, b_s)) in bin_sums.into_iter().enumerate() {
        if cnt == 0 {
            continue;
        }
        let c_f = cnt as f64;
        let mp = p_s / c_f;
        let ma = a_s / c_f;
        let gap = ma - mp;
        weighted_sq_gap += c_f * gap * gap;
        weighted_abs_gap += c_f * gap.abs();

        bins.push(CalibrationBin {
            bin_index: idx,
            range_min: round4(idx as f64 * bin_width),
            range_max: round4(((idx + 1) as f64 * bin_width).min(1.0)),
            count: cnt,
            mean_predicted: round4(mp),
            actual_recall_rate: round4(ma),
            calibration_gap: round4(gap),
            brier_component: round4(b_s / c_f),
        });
    }

    let rmse = (weighted_sq_gap / n_f).sqrt();
    let ece = weighted_abs_gap / n_f;

    let diagnosis = if n < 10 {
        "insufficient_data"
    } else if bias < -0.05 {
        "overconfident_model"
    } else if bias > 0.05 {
        "underconfident_model"
    } else {
        "well_calibrated"
    };

    RetentionCalibrationReport {
        total_evaluated_reviews: n,
        initial_reviews_skipped: initial_skipped,
        replayed_reviews_count: replayed_count,
        brier_score: round4(brier_score),
        rmse: round4(rmse),
        ece: round4(ece),
        log_loss: round4(log_loss),
        mean_predicted_retention: round4(mean_pred),
        mean_actual_retention: round4(mean_actual),
        calibration_bias: round4(bias),
        diagnosis: diagnosis.to_string(),
        bins,
    }
}

/// 执行词库健康体检：合并保留率校准 + 水蛭卡（Leech）& 畸高难度词条识别
pub fn audit_deck_health(
    state: &AppStateData,
    today: NaiveDate,
    cal_cfg: &CalibrationConfig,
    health_cfg: &HealthAuditConfig,
) -> DeckHealthReport {
    let calibration = compute_retention_calibration(&state.review_logs, cal_cfg);

    // 统计每张卡的历史复习次数与日志遗忘次数
    let mut card_review_counts: HashMap<&str, (usize, u32)> = HashMap::new();
    for log in &state.review_logs {
        if let Some(ref deck) = health_cfg.deck_id {
            if &log.deck_id != deck {
                continue;
            }
        }
        let ent = card_review_counts.entry(log.card_id.as_str()).or_insert((0, 0));
        ent.0 += 1;
        if log.grade == 1 {
            ent.1 += 1;
        }
    }

    let mut total_cards = 0usize;
    let mut studied_cards = 0usize;
    let mut diff_sum = 0.0;
    let mut diff_cnt = 0usize;
    let mut stab_sum = 0.0;
    let mut stab_cnt = 0usize;

    let mut issues = Vec::new();
    let mut leech_count = 0usize;
    let mut high_diff_count = 0usize;
    let mut fragile_count = 0usize;
    let mut overdue_count = 0usize;

    for card in &state.cards {
        if let Some(ref deck) = health_cfg.deck_id {
            if &card.deck_id != deck {
                continue;
            }
        }
        total_cards += 1;

        let (log_reviews, log_lapses) = card_review_counts
            .get(card.id.as_str())
            .copied()
            .unwrap_or((0, 0));
        let eff_lapses = card.lapses.max(log_lapses);
        let eff_reviews = log_reviews.max((card.repetitions + eff_lapses) as usize);

        if card.status != MasteryStatus::New || eff_reviews > 0 || card.stability > 0.0 {
            studied_cards += 1;
        }
        if card.difficulty > 0.0 {
            diff_sum += card.difficulty;
            diff_cnt += 1;
        }
        if card.stability > 0.0 {
            stab_sum += card.stability;
            stab_cnt += 1;
        }

        let lapse_rate = if eff_reviews > 0 {
            eff_lapses as f64 / eff_reviews as f64
        } else {
            0.0
        };

        let overdue_days = card
            .next_review
            .as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            .map(|due| (today - due).num_days().max(0))
            .unwrap_or(0);

        let is_leech = eff_lapses >= health_cfg.leech_lapse_threshold
            || (eff_lapses >= health_cfg.leech_min_lapses_with_rate
                && lapse_rate >= health_cfg.leech_min_lapse_rate);
        let is_high_difficulty = card.difficulty >= health_cfg.high_difficulty_threshold;
        let is_fragile = eff_reviews >= 3
            && card.stability > 0.0
            && card.stability < health_cfg.fragile_stability_threshold;
        let is_severely_overdue =
            card.status != MasteryStatus::New && overdue_days >= health_cfg.severe_overdue_days;

        if is_leech {
            leech_count += 1;
        }
        if is_high_difficulty {
            high_diff_count += 1;
        }
        if is_fragile {
            fragile_count += 1;
        }
        if is_severely_overdue {
            overdue_count += 1;
        }

        if is_leech || is_high_difficulty || is_fragile || is_severely_overdue {
            let mut flags = Vec::new();
            if is_leech {
                flags.push("LEECH".to_string());
            }
            if is_high_difficulty {
                flags.push("HIGH_DIFFICULTY".to_string());
            }
            if is_fragile {
                flags.push("FRAGILE_STABILITY".to_string());
            }
            if is_severely_overdue {
                flags.push("SEVERELY_OVERDUE".to_string());
            }

            let severity_score = round2(
                eff_lapses as f64 * 12.0
                    + lapse_rate * 40.0
                    + if is_high_difficulty {
                        (card.difficulty - 7.0).max(0.0) * 8.0
                    } else {
                        0.0
                    }
                    + if is_fragile { 15.0 } else { 0.0 }
                    + (overdue_days as f64).min(60.0) * 0.5,
            );

            let recommendation = if is_leech && is_high_difficulty {
                "拆分复杂词条并补充语境例句或词根助记，必要时暂停后重新学习".to_string()
            } else if is_leech {
                "高频遗忘水蛭卡：建议改写卡片释义、增加对比词或例句锚点".to_string()
            } else if is_high_difficulty {
                "难度偏高：建议拆细知识点或增加音标/视觉助记提示".to_string()
            } else if is_fragile {
                "多次复习但稳定性偏低：建议缩短单次信息量并结合主动回忆造句".to_string()
            } else {
                "严重逾期：建议纳入集中清理队列优先复盘".to_string()
            };

            issues.push(CardHealthIssue {
                card_id: card.id.clone(),
                deck_id: card.deck_id.clone(),
                front: card.front.clone(),
                group_name: card.group_name.clone(),
                lapses: eff_lapses,
                review_count: eff_reviews,
                lapse_rate: round4(lapse_rate),
                difficulty: round2(card.difficulty),
                stability: round2(card.stability),
                overdue_days,
                is_leech,
                is_high_difficulty,
                is_fragile,
                is_severely_overdue,
                severity_score,
                flags,
                recommendation,
            });
        }
    }

    issues.sort_by(|a, b| {
        b.severity_score
            .total_cmp(&a.severity_score)
            .then_with(|| a.card_id.cmp(&b.card_id))
    });

    let leeches: Vec<CardHealthIssue> = issues.iter().filter(|i| i.is_leech).cloned().collect();
    let high_difficulty_cards: Vec<CardHealthIssue> = issues
        .iter()
        .filter(|i| i.is_high_difficulty)
        .cloned()
        .collect();

    let denom = studied_cards.max(1) as f64;
    let leech_ratio = round4(leech_count as f64 / denom);
    let high_diff_ratio = high_diff_count as f64 / denom;
    let overdue_ratio = overdue_count as f64 / denom;

    // 综合健康分（0..100）：结合水蛭率、高难占比、严重逾期与模型校准 RMSE
    let penalty = leech_ratio * 120.0
        + high_diff_ratio * 40.0
        + overdue_ratio * 30.0
        + calibration.rmse * 50.0;
    let health_score = round2((100.0 - penalty).clamp(0.0, 100.0));

    DeckHealthReport {
        deck_filter: health_cfg.deck_id.clone(),
        generated_date: today.format("%Y-%m-%d").to_string(),
        total_cards,
        studied_cards,
        leech_count,
        high_difficulty_count: high_diff_count,
        fragile_count,
        severely_overdue_count: overdue_count,
        leech_ratio,
        avg_difficulty: if diff_cnt > 0 {
            round2(diff_sum / diff_cnt as f64)
        } else {
            0.0
        },
        avg_stability: if stab_cnt > 0 {
            round2(stab_sum / stab_cnt as f64)
        } else {
            0.0
        },
        health_score,
        calibration,
        issues,
        leeches,
        high_difficulty_cards,
    }
}

fn sanitize_tsv_field(raw: &str) -> String {
    raw.replace(['\t', '\r', '\n'], " ").trim().to_string()
}

/// 零外部新增依赖的标准化 JSON 导出
pub fn export_health_report_json(report: &DeckHealthReport) -> Result<String, String> {
    serde_json::to_string_pretty(report).map_err(|e| format!("序列化健康审计报告失败: {}", e))
}

/// 零外部依赖的标准化问题卡片 TSV 导出（适用于 Excel / Pandas / Anki 分析）
pub fn export_health_issues_tsv(report: &DeckHealthReport) -> String {
    let mut out = String::from(
        "card_id\tdeck_id\tgroup_name\tfront\tflags\tlapses\treview_count\tlapse_rate\tdifficulty\tstability\toverdue_days\tseverity_score\trecommendation\n",
    );
    for issue in &report.issues {
        let row = [
            sanitize_tsv_field(&issue.card_id),
            sanitize_tsv_field(&issue.deck_id),
            sanitize_tsv_field(&issue.group_name),
            sanitize_tsv_field(&issue.front),
            sanitize_tsv_field(&issue.flags.join(",")),
            issue.lapses.to_string(),
            issue.review_count.to_string(),
            format!("{:.4}", issue.lapse_rate),
            format!("{:.2}", issue.difficulty),
            format!("{:.2}", issue.stability),
            issue.overdue_days.to_string(),
            format!("{:.2}", issue.severity_score),
            sanitize_tsv_field(&issue.recommendation),
        ]
        .join("\t");
        out.push_str(&row);
        out.push('\n');
    }
    out
}

/// 零外部依赖的标准化保留率校准分桶 TSV 导出
pub fn export_calibration_bins_tsv(cal: &RetentionCalibrationReport) -> String {
    let mut out = format!(
        "# evaluated={}\tbrier_score={:.4}\trmse={:.4}\tece={:.4}\tdiagnosis={}\n",
        cal.total_evaluated_reviews, cal.brier_score, cal.rmse, cal.ece, cal.diagnosis
    );
    out.push_str(
        "bin_index\trange_min\trange_max\tcount\tmean_predicted\tactual_recall_rate\tcalibration_gap\tbrier_component\n",
    );
    for b in &cal.bins {
        out.push_str(&format!(
            "{}\t{:.4}\t{:.4}\t{}\t{:.4}\t{:.4}\t{:.4}\t{:.4}\n",
            b.bin_index,
            b.range_min,
            b.range_max,
            b.count,
            b.mean_predicted,
            b.actual_recall_rate,
            b.calibration_gap,
            b.brier_component
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Deck, SchedulerKind};

    fn make_log(
        date: &str,
        card_id: &str,
        deck_id: &str,
        grade: u8,
        predicted_r: Option<f64>,
    ) -> ReviewLogEntry {
        ReviewLogEntry {
            date: date.into(),
            card_id: card_id.into(),
            deck_id: deck_id.into(),
            grade,
            scheduler: SchedulerKind::Fsrs,
            predicted_retrievability: predicted_r,
            elapsed_days: None,
        }
    }

    #[test]
    fn calibration_exact_brier_score_rmse_and_overconfident_diagnosis() {
        // 10 samples at predicted R = 0.90 where 9 recall and 1 forgets -> actual = 0.90 (perfectly calibrated!)
        // Brier = (9 * 0.1^2 + 1 * 0.9^2) / 10 = (0.09 + 0.81) / 10 = 0.09, RMSE = 0.0
        let mut logs = Vec::new();
        for i in 0..10 {
            let grade = if i == 0 { 1 } else { 3 };
            logs.push(make_log(
                &format!("2026-12-{:02}", 10 + i),
                &format!("c-{i}"),
                "cet6",
                grade,
                Some(0.90),
            ));
        }
        let cal = compute_retention_calibration(&logs, &CalibrationConfig::default());
        assert_eq!(cal.total_evaluated_reviews, 10);
        assert!((cal.brier_score - 0.09).abs() < 1e-4);
        assert!(cal.rmse < 1e-4);
        assert!(cal.ece < 1e-4);
        assert_eq!(cal.diagnosis, "well_calibrated");
        assert_eq!(cal.bins.len(), 1);

        // Now test overconfident model: predicted 0.90 across 12 reviews, but actual recall is only 50%
        let over_logs: Vec<ReviewLogEntry> = (0..12)
            .map(|i| {
                make_log(
                    &format!("2026-12-{:02}", 10 + i),
                    &format!("o-{i}"),
                    "cet6",
                    if i % 2 == 0 { 3 } else { 1 },
                    Some(0.90),
                )
            })
            .collect();
        let over_cal = compute_retention_calibration(&over_logs, &CalibrationConfig::default());
        assert_eq!(over_cal.diagnosis, "overconfident_model");
        assert!((over_cal.calibration_bias - (-0.40)).abs() < 1e-4);
        assert!((over_cal.rmse - 0.40).abs() < 1e-4);
    }

    #[test]
    fn calibration_replays_fsrs_history_when_predicted_retrievability_missing() {
        // Legacy review logs without predicted_retrievability field
        let logs = vec![
            make_log("2026-12-01", "card-1", "cet6", 3, None), // initial -> skipped
            make_log("2026-12-04", "card-1", "cet6", 3, None), // 3 days after Good (~R=0.9)
            make_log("2026-12-12", "card-1", "cet6", 1, None), // lapse
            make_log("2026-12-13", "card-1", "cet6", 3, None), // recovery
        ];
        let cal = compute_retention_calibration(&logs, &CalibrationConfig::default());
        assert_eq!(cal.initial_reviews_skipped, 1);
        assert_eq!(cal.replayed_reviews_count, 3);
        assert_eq!(cal.total_evaluated_reviews, 3);
        assert!(cal.mean_predicted_retention > 0.5 && cal.mean_predicted_retention <= 1.0);
        assert!(cal.brier_score > 0.0 && cal.brier_score < 1.0);
    }

    #[test]
    fn deck_health_audit_flags_leeches_high_difficulty_and_exports_json_tsv() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let mut healthy = make_replay_card("ok-1", "cet6");
        healthy.front = "resilient".into();
        healthy.status = MasteryStatus::Mastered;
        healthy.stability = 35.0;
        healthy.difficulty = 4.2;
        healthy.repetitions = 6;
        healthy.next_review = Some("2027-01-15".into());

        let mut leech = make_replay_card("leech-1", "cet6");
        leech.front = "perspicacious\t(trap)".into();
        leech.group_name = "Group 7".into();
        leech.status = MasteryStatus::Learning;
        leech.stability = 1.1;
        leech.difficulty = 9.3;
        leech.lapses = 6;
        leech.repetitions = 2;
        leech.next_review = Some("2026-12-01".into()); // 19 days overdue

        let mut hard_only = make_replay_card("hard-1", "cet6");
        hard_only.front = "obfuscate".into();
        hard_only.status = MasteryStatus::Review;
        hard_only.stability = 6.0;
        hard_only.difficulty = 8.9;
        hard_only.lapses = 1;
        hard_only.repetitions = 4;
        hard_only.next_review = Some("2026-12-22".into());

        let state = AppStateData {
            decks: vec![Deck {
                id: "cet6".into(),
                name: "CET-6".into(),
                subtitle: String::new(),
                icon: "🎓".into(),
                category: "vocab".into(),
            }],
            cards: vec![healthy, leech, hard_only],
            quick_jots: vec![],
            daily_reviewed_count: 0,
            streak_days: 5,
            last_study_date: "2026-12-20".into(),
            obsidian_vault_path: None,
            scheduler: SchedulerKind::Fsrs,
            review_logs: vec![
                make_log("2026-12-10", "leech-1", "cet6", 1, Some(0.85)),
                make_log("2026-12-12", "ok-1", "cet6", 3, Some(0.92)),
            ],
        };

        let report = audit_deck_health(
            &state,
            today,
            &CalibrationConfig::default(),
            &HealthAuditConfig::default(),
        );
        assert_eq!(report.total_cards, 3);
        assert_eq!(report.leech_count, 1);
        assert_eq!(report.high_difficulty_count, 2);
        assert_eq!(report.fragile_count, 1);
        assert_eq!(report.severely_overdue_count, 1);
        assert_eq!(report.issues[0].card_id, "leech-1");
        assert!(report.issues[0].is_leech && report.issues[0].is_high_difficulty);
        assert!(report.health_score < 100.0);

        // JSON export round-trip
        let json_str = export_health_report_json(&report).expect("json export");
        let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("valid json");
        assert_eq!(parsed["leech_count"], 1);
        assert_eq!(parsed["high_difficulty_count"], 2);

        // TSV exports sanitize embedded tabs and emit exact 13 columns per row
        let issues_tsv = export_health_issues_tsv(&report);
        let issue_lines: Vec<&str> = issues_tsv.lines().collect();
        assert_eq!(issue_lines.len(), 3); // header + 2 flagged cards
        for ln in issue_lines {
            assert_eq!(ln.split('\t').count(), 13, "unexpected TSV column count in: {ln}");
        }

        let bins_tsv = export_calibration_bins_tsv(&report.calibration);
        assert!(bins_tsv.starts_with("# evaluated=2"));
        assert!(bins_tsv.contains("bin_index\trange_min\trange_max"));
    }

    #[test]
    fn empty_logs_underconfident_diagnosis_and_strict_hard_mode() {
        // Empty logs -> insufficient_data, zero panic
        let empty = compute_retention_calibration(&[], &CalibrationConfig::default());
        assert_eq!(empty.total_evaluated_reviews, 0);
        assert_eq!(empty.diagnosis, "insufficient_data");
        assert!(empty.bins.is_empty());

        // Underconfident model: predicted 0.70, actual 100% pass (12 Hard reviews)
        let hard_logs: Vec<ReviewLogEntry> = (0..12)
            .map(|i| make_log(&format!("2026-12-{:02}", 10 + i), &format!("h-{i}"), "d", 2, Some(0.70)))
            .collect();
        let cal_default = compute_retention_calibration(&hard_logs, &CalibrationConfig::default());
        assert_eq!(cal_default.diagnosis, "underconfident_model");
        assert!((cal_default.mean_actual_retention - 1.0).abs() < 1e-4);

        // When hard_counts_as_recall == false, grade=2 counts as lapse (actual = 0.0 -> overconfident)
        let strict_cfg = CalibrationConfig {
            hard_counts_as_recall: false,
            ..CalibrationConfig::default()
        };
        let cal_strict = compute_retention_calibration(&hard_logs, &strict_cfg);
        assert_eq!(cal_strict.diagnosis, "overconfident_model");
        assert!(cal_strict.mean_actual_retention < 1e-6);
    }

    #[test]
    fn storage_engine_records_predicted_retrievability_for_live_calibration() {
        use crate::storage::StorageEngine;
        let mut state = StorageEngine::default_initial_state();
        state.scheduler = SchedulerKind::Fsrs;
        let d0 = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();

        assert!(StorageEngine::apply_review_with_scheduler(&mut state, "tech-1", ReviewGrade::Good, d0));
        assert!(state.review_logs[0].predicted_retrievability.is_none());

        assert!(StorageEngine::apply_review_with_scheduler(&mut state, "tech-1", ReviewGrade::Good, d1));
        assert!(state.review_logs[1].predicted_retrievability.is_some());
        assert_eq!(state.review_logs[1].elapsed_days, Some(3));

        let cal = compute_retention_calibration(&state.review_logs, &CalibrationConfig::default());
        assert_eq!(cal.total_evaluated_reviews, 1);
        assert_eq!(cal.replayed_reviews_count, 0);
        assert!(cal.mean_predicted_retention > 0.85 && cal.mean_predicted_retention < 0.95);
    }
}
