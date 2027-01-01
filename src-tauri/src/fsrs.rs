//! FSRS v4.5 / v5 间隔重复调度算法实现（Free Spaced Repetition Scheduler）
//!
//! 数学公式严格依据公开 FSRS-5 规范（19 组默认权重 `w[0..19]`，幂律遗忘曲线 $R(t, S) = (1 + F \cdot t / S)^C$，
//! 其中 $F = 19/81, C = -0.5$，保证 $t = S$ 时 $R(S, S) = 0.90$）。
//! 支持从旧版 SM-2 卡片平滑迁移（当 `stability == 0` 且 `interval > 0` 时自动自举 S 与 D）。

use crate::models::{IntervalPreview, MasteryStatus, MemoryCard, ReviewGrade, SchedulerKind};
use chrono::{Duration, Local, NaiveDate};

const FACTOR: f64 = 19.0 / 81.0;
const DECAY: f64 = -0.5;

/// FSRS-5 默认 19 参数模型配置
#[derive(Debug, Clone, Copy)]
pub struct FsrsParams {
    pub w: [f64; 19],
    pub request_retention: f64,
    pub maximum_interval: u32,
}

impl Default for FsrsParams {
    fn default() -> Self {
        Self {
            w: [
                0.40255,  // w0: initial stability (Again)
                1.18385,  // w1: initial stability (Hard)
                3.173,    // w2: initial stability (Good)
                15.69105, // w3: initial stability (Easy)
                7.1949,   // w4: initial difficulty base
                0.5345,   // w5: initial difficulty slope
                1.4604,   // w6: difficulty delta scaling
                0.0046,   // w7: difficulty mean reversion weight
                1.54575,  // w8: recall stability exp factor
                0.1192,   // w9: recall stability S exponent
                1.01925,  // w10: recall stability retrievability sensitivity
                1.9395,   // w11: forget stability base
                0.11,     // w12: forget stability D exponent
                0.29605,  // w13: forget stability S exponent
                2.2698,   // w14: forget stability retrievability factor
                0.2315,   // w15: hard penalty multiplier
                2.9898,   // w16: easy bonus multiplier
                0.51655,  // w17: same-day review stability scaling
                0.6621,   // w18: same-day review rating offset
            ],
            request_retention: 0.9,
            maximum_interval: 36_500,
        }
    }
}

/// 幂律遗忘曲线 $R(t, S) = (1 + F \cdot t / S)^C$，当 $t = S$ 时恒等于 0.9
pub fn forgetting_curve(elapsed_days: f64, stability: f64) -> f64 {
    if stability <= 0.0 {
        return 0.0;
    }
    let t = elapsed_days.max(0.0);
    (1.0 + FACTOR * t / stability).powf(DECAY).clamp(0.0, 1.0)
}

/// 由稳定性 S 和目标记忆保持率反推最优复习间隔（天）
pub fn next_interval(stability: f64, request_retention: f64, max_interval: u32) -> u32 {
    if stability <= 0.0 {
        return 1;
    }
    let r = request_retention.clamp(0.5, 0.99);
    let raw = (stability / FACTOR) * (r.powf(1.0 / DECAY) - 1.0);
    let rounded = raw.round() as i64;
    rounded.clamp(1, max_interval as i64) as u32
}

fn clamp_difficulty(d: f64) -> f64 {
    d.clamp(1.0, 10.0)
}

pub fn init_stability(params: &FsrsParams, grade: ReviewGrade) -> f64 {
    let idx = (grade as usize).saturating_sub(1).min(3);
    params.w[idx].max(0.1)
}

pub fn init_difficulty(params: &FsrsParams, grade: ReviewGrade) -> f64 {
    let g = (grade as u8) as f64;
    let d = params.w[4] - (params.w[5] * (g - 1.0)).exp() + 1.0;
    clamp_difficulty(d)
}

pub fn next_difficulty(params: &FsrsParams, d: f64, grade: ReviewGrade) -> f64 {
    let g = (grade as u8) as f64;
    let delta_d = -params.w[6] * (g - 3.0);
    // FSRS-5 线性阻尼更新 + 向 D0(Easy) 均值回归
    let next_d = d + delta_d * ((10.0 - d) / 9.0);
    let d0_easy = init_difficulty(params, ReviewGrade::Easy);
    let mean_reverted = params.w[7] * d0_easy + (1.0 - params.w[7]) * next_d;
    clamp_difficulty(mean_reverted)
}

pub fn short_term_stability(params: &FsrsParams, s: f64, grade: ReviewGrade) -> f64 {
    let g = (grade as u8) as f64;
    (s * (params.w[17] * (g - 3.0 + params.w[18])).exp()).max(0.1)
}

pub fn next_recall_stability(
    params: &FsrsParams,
    d: f64,
    s: f64,
    r: f64,
    grade: ReviewGrade,
) -> f64 {
    let hard_penalty = if grade == ReviewGrade::Hard {
        params.w[15]
    } else {
        1.0
    };
    let easy_bonus = if grade == ReviewGrade::Easy {
        params.w[16]
    } else {
        1.0
    };
    let factor = (params.w[8]).exp()
        * (11.0 - d)
        * s.powf(-params.w[9])
        * ((params.w[10] * (1.0 - r)).exp() - 1.0)
        * hard_penalty
        * easy_bonus;
    (s * (1.0 + factor)).max(0.1)
}

pub fn next_forget_stability(params: &FsrsParams, d: f64, s: f64, r: f64) -> f64 {
    let post_lapse = params.w[11]
        * d.powf(-params.w[12])
        * ((s + 1.0).powf(params.w[13]) - 1.0)
        * (params.w[14] * (1.0 - r)).exp();
    post_lapse.min(s).max(0.1)
}

/// 计算卡片在指定日期时的已过去天数与实时记忆提取概率 R
pub fn current_retrievability(card: &MemoryCard, today: NaiveDate) -> (u32, f64) {
    if card.stability <= 0.0 {
        return (0, 1.0);
    }
    let elapsed = card
        .last_review
        .as_deref()
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        .map(|prev| (today - prev).num_days().max(0) as u32)
        .unwrap_or(card.elapsed_days);
    let r = forgetting_curve(elapsed as f64, card.stability);
    (elapsed, r)
}

/// 当从旧版 SM-2 卡片切到 FSRS 时，若卡片已有历史间隔但无 FSRS 状态，先进行平滑自举
fn bootstrap_legacy_sm2_card(card: &mut MemoryCard) {
    if card.stability <= 0.0 && (card.interval > 0 || card.repetitions > 0) {
        card.stability = (card.interval.max(1) as f64).max(0.5);
        let mapped_d = 10.0 - ((card.ease_factor as f64 - 1.3) * 4.0);
        card.difficulty = clamp_difficulty(mapped_d);
    }
}

/// 在指定日期上执行 FSRS-5 复习调度并原地更新卡片状态
pub fn apply_fsrs_review_on_date(
    card: &mut MemoryCard,
    grade: ReviewGrade,
    today: NaiveDate,
    params: &FsrsParams,
) {
    bootstrap_legacy_sm2_card(card);

    let is_first_review = card.stability <= 0.0 && card.repetitions == 0;

    if is_first_review {
        card.elapsed_days = 0;
        card.stability = init_stability(params, grade);
        card.difficulty = init_difficulty(params, grade);
        card.retrievability = 1.0;

        match grade {
            ReviewGrade::Again => {
                card.lapses += 1;
                card.repetitions = 0;
                card.scheduled_days = 0;
                card.status = MasteryStatus::Learning;
            }
            ReviewGrade::Hard => {
                card.repetitions = 1;
                card.scheduled_days =
                    next_interval(card.stability, params.request_retention, params.maximum_interval)
                        .min(2);
                card.status = MasteryStatus::Learning;
            }
            ReviewGrade::Good => {
                card.repetitions = 1;
                card.scheduled_days =
                    next_interval(card.stability, params.request_retention, params.maximum_interval);
                card.status = MasteryStatus::Review;
            }
            ReviewGrade::Easy => {
                card.repetitions = 1;
                card.scheduled_days =
                    next_interval(card.stability, params.request_retention, params.maximum_interval)
                        .max(4);
                card.status = if card.scheduled_days >= 14 {
                    MasteryStatus::Mastered
                } else {
                    MasteryStatus::Review
                };
            }
        }
    } else {
        let (elapsed, r) = current_retrievability(card, today);
        card.elapsed_days = elapsed;
        card.retrievability = (r * 10_000.0).round() / 10_000.0;

        let new_d = next_difficulty(params, card.difficulty.max(1.0), grade);
        let new_s = if elapsed == 0 {
            short_term_stability(params, card.stability, grade)
        } else if grade == ReviewGrade::Again {
            next_forget_stability(params, new_d, card.stability, r)
        } else {
            next_recall_stability(params, new_d, card.stability, r, grade)
        };

        card.difficulty = (new_d * 10_000.0).round() / 10_000.0;
        card.stability = (new_s * 10_000.0).round() / 10_000.0;

        match grade {
            ReviewGrade::Again => {
                card.lapses += 1;
                card.repetitions = 0;
                card.scheduled_days = 0;
                card.status = MasteryStatus::Learning;
            }
            ReviewGrade::Hard => {
                card.repetitions += 1;
                let base_days =
                    next_interval(card.stability, params.request_retention, params.maximum_interval);
                card.scheduled_days = base_days.max(1);
                card.status = MasteryStatus::Review;
            }
            ReviewGrade::Good => {
                card.repetitions += 1;
                card.scheduled_days =
                    next_interval(card.stability, params.request_retention, params.maximum_interval);
                card.status = if card.scheduled_days >= 21 {
                    MasteryStatus::Mastered
                } else {
                    MasteryStatus::Review
                };
            }
            ReviewGrade::Easy => {
                card.repetitions += 1;
                let good_s = if elapsed == 0 {
                    short_term_stability(params, card.stability, ReviewGrade::Good)
                } else {
                    card.stability
                };
                let good_days =
                    next_interval(good_s, params.request_retention, params.maximum_interval);
                let easy_days =
                    next_interval(card.stability, params.request_retention, params.maximum_interval);
                card.scheduled_days = easy_days.max(good_days.saturating_add(1));
                card.status = if card.scheduled_days >= 14 {
                    MasteryStatus::Mastered
                } else {
                    MasteryStatus::Review
                };
            }
        }
    }

    card.interval = card.scheduled_days;
    card.last_review = Some(today.format("%Y-%m-%d").to_string());
    let next_date = today + Duration::days(card.scheduled_days as i64);
    card.next_review = Some(next_date.format("%Y-%m-%d").to_string());
}

/// 使用系统当前本地日期执行 FSRS-5 复习更新
pub fn apply_fsrs_review(card: &mut MemoryCard, grade: ReviewGrade) {
    let today = Local::now().date_naive();
    let params = FsrsParams::default();
    apply_fsrs_review_on_date(card, grade, today, &params);
}

/// 无副作用预览卡片在四个评分档位下的下次间隔天数
pub fn preview_fsrs_intervals(card: &MemoryCard, today: NaiveDate) -> IntervalPreview {
    let params = FsrsParams::default();
    let sim = |g: ReviewGrade| -> u32 {
        let mut clone = card.clone();
        apply_fsrs_review_on_date(&mut clone, g, today, &params);
        clone.scheduled_days
    };
    IntervalPreview {
        scheduler: SchedulerKind::Fsrs,
        again_days: sim(ReviewGrade::Again),
        hard_days: sim(ReviewGrade::Hard),
        good_days: sim(ReviewGrade::Good),
        easy_days: sim(ReviewGrade::Easy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::CardKind;

    fn sample_new_card() -> MemoryCard {
        MemoryCard {
            id: "fsrs-card-1".into(),
            deck_id: "cet6-core".into(),
            group_name: "第1组".into(),
            kind: CardKind::Vocab,
            front: "ubiquitous".into(),
            back: "无处不在的".into(),
            pos: Some("adj.".into()),
            phonetic: None,
            note: None,
            tags: vec!["CET6".into()],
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

    #[test]
    fn forgetting_curve_matches_90_percent_at_stability() {
        let s = 12.5;
        let r = forgetting_curve(s, s);
        assert!((r - 0.9).abs() < 1e-9, "expected R(S, S) = 0.9, got {}", r);
        assert_eq!(forgetting_curve(0.0, s), 1.0);
        assert!(forgetting_curve(30.0, s) < 0.9);
    }

    #[test]
    fn fsrs_intervals_grow_on_good_and_reset_on_again() {
        let params = FsrsParams::default();
        let mut card = sample_new_card();
        let d0 = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();

        // 首次 Good 复习
        apply_fsrs_review_on_date(&mut card, ReviewGrade::Good, d0, &params);
        assert_eq!(card.repetitions, 1);
        assert!(card.stability > 2.5);
        assert!(card.difficulty >= 1.0 && card.difficulty <= 10.0);
        assert!(card.scheduled_days >= 2);
        let first_interval = card.scheduled_days;

        // 按计划天数后再次 Good 复习，稳定性和间隔应显著增长
        let d1 = d0 + Duration::days(first_interval as i64);
        apply_fsrs_review_on_date(&mut card, ReviewGrade::Good, d1, &params);
        assert_eq!(card.elapsed_days, first_interval);
        assert!(card.retrievability > 0.85 && card.retrievability <= 0.95);
        assert!(card.scheduled_days > first_interval);
        let second_interval = card.scheduled_days;

        // 再次 Easy 复习应进入 Mastered
        let d2 = d1 + Duration::days(second_interval as i64);
        apply_fsrs_review_on_date(&mut card, ReviewGrade::Easy, d2, &params);
        assert!(card.scheduled_days > second_interval);
        assert_eq!(card.status, MasteryStatus::Mastered);

        // 遗忘 Again：稳定性下降、lapses 增加、间隔清零重新学习
        let pre_lapse_s = card.stability;
        let d3 = d2 + Duration::days(card.scheduled_days as i64);
        apply_fsrs_review_on_date(&mut card, ReviewGrade::Again, d3, &params);
        assert_eq!(card.lapses, 1);
        assert_eq!(card.scheduled_days, 0);
        assert_eq!(card.status, MasteryStatus::Learning);
        assert!(card.stability < pre_lapse_s);
    }

    #[test]
    fn fsrs_preview_is_monotonically_ordered() {
        let card = sample_new_card();
        let today = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let prev = preview_fsrs_intervals(&card, today);
        assert_eq!(prev.scheduler, SchedulerKind::Fsrs);
        assert_eq!(prev.again_days, 0);
        assert!(prev.again_days <= prev.hard_days);
        assert!(prev.hard_days <= prev.good_days);
        assert!(prev.good_days <= prev.easy_days);
    }

    #[test]
    fn legacy_sm2_card_bootstraps_smoothly_into_fsrs() {
        let params = FsrsParams::default();
        let mut legacy = sample_new_card();
        legacy.interval = 7;
        legacy.repetitions = 3;
        legacy.ease_factor = 2.4;
        legacy.status = MasteryStatus::Review;
        legacy.last_review = Some("2026-12-01".into());
        // stability == 0 模拟来自 v0.2.0 的旧卡片
        let today = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();
        apply_fsrs_review_on_date(&mut legacy, ReviewGrade::Good, today, &params);

        assert!(legacy.stability > 7.0);
        assert!(legacy.difficulty >= 1.0 && legacy.difficulty <= 10.0);
        assert_eq!(legacy.elapsed_days, 7);
        assert!(legacy.scheduled_days > 7);
    }
}
