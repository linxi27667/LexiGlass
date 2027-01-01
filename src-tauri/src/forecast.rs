//! 30/90 天复习负荷预测引擎（确定性队列传播 + 蒙特卡洛随机模拟）
//!
//! 基于 `fsrs.rs` 的 FSRS-5 幂律遗忘曲线与稳定性/难度转移方程，结合当前卡片的
//! `stability (S)`、`difficulty (D)`、目标保留率 `R` 与每日新卡预算：
//! - 确定性引擎：以紧凑 `(stability_bin, difficulty_bin)` 概率流传播精确计算未来 30/90 天每日期望复习量与遗忘量；
//! - 蒙特卡洛引擎：内置零依赖确定性 `SplitMix64` PRNG，执行多轮独立随机演进，输出均值、`p50`/`p90`/`min`/`max` 分布；
//! - 峰值拥堵预警与二分求解建议每日新卡上限（确保未来窗口内日峰值负荷不超过给定阈值）。

use crate::fsrs::{
    forgetting_curve, init_difficulty, init_stability, next_difficulty, next_forget_stability,
    next_interval, next_recall_stability, FsrsParams,
};
use crate::models::{MasteryStatus, MemoryCard, ReviewGrade};
use chrono::{Duration, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 预测运行模式
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ForecastMode {
    #[default]
    Deterministic,
    MonteCarlo { trials: usize, seed: u64 },
}

/// 复习负荷预测配置
#[derive(Debug, Clone)]
pub struct ForecastConfig {
    pub horizon_days: u32,
    pub daily_new_cards: usize,
    pub target_retention: f64,
    pub daily_review_cap_warning: usize,
    pub mode: ForecastMode,
    pub deck_id: Option<String>,
    /// 若为 true，则即使当前卡组剩余未学新卡不足，也按 `daily_new_cards` 持续引入新卡以测算稳态负荷
    pub assume_infinite_new_pool: bool,
    pub params: FsrsParams,
}

impl Default for ForecastConfig {
    fn default() -> Self {
        Self::days_30()
    }
}

impl ForecastConfig {
    pub fn days_30() -> Self {
        Self {
            horizon_days: 30,
            daily_new_cards: 20,
            target_retention: 0.90,
            daily_review_cap_warning: 120,
            mode: ForecastMode::Deterministic,
            deck_id: None,
            assume_infinite_new_pool: false,
            params: FsrsParams::default(),
        }
    }

    pub fn days_90() -> Self {
        Self {
            horizon_days: 90,
            ..Self::days_30()
        }
    }

    fn effective_params(&self) -> FsrsParams {
        let mut p = self.params;
        p.request_retention = self.target_retention.clamp(0.70, 0.98);
        p
    }
}

/// 单日复习负荷预测点
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DailyWorkloadPoint {
    pub day_index: u32,
    pub date: String,
    pub expected_reviews: f64,
    pub p50_reviews: usize,
    pub p90_reviews: usize,
    pub min_reviews: usize,
    pub max_reviews: usize,
    pub expected_new: f64,
    pub expected_lapses: f64,
    pub total_load: f64,
    pub congested: bool,
}

/// 峰值拥堵预警条目
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CongestionAlert {
    pub day_index: u32,
    pub date: String,
    pub projected_reviews: usize,
    pub p90_reviews: usize,
    pub cap_threshold: usize,
    pub overload_ratio: f64,
    pub severity: String, // "warning" | "critical"
}

/// 30/90 天复习负荷完整预测报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkloadForecastReport {
    pub horizon_days: u32,
    pub mode: String,
    pub target_retention: f64,
    pub daily_new_cards: usize,
    pub daily_review_cap_warning: usize,
    pub active_cards_count: usize,
    pub new_cards_available: usize,
    pub total_expected_reviews: f64,
    pub total_expected_new: f64,
    pub total_expected_lapses: f64,
    pub average_daily_reviews: f64,
    pub peak_day_index: u32,
    pub peak_day_date: String,
    pub peak_expected_reviews: f64,
    pub peak_p90_reviews: usize,
    pub congestion_days_count: usize,
    pub congestion_alerts: Vec<CongestionAlert>,
    pub recommended_daily_new_cap: usize,
    pub estimated_reviews_per_new_card: f64,
    pub daily_points: Vec<DailyWorkloadPoint>,
}

/// 零依赖确定性 SplitMix64 伪随机数发生器（用于可复现蒙特卡洛模拟）
#[derive(Debug, Clone)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed },
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        // 53-bit uniform double in [0.0, 1.0)
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }
}

#[derive(Debug, Clone, Copy)]
struct SimCard {
    due_day: usize,
    elapsed_at_due: u32,
    stability: f64,
    difficulty: f64,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// 从卡片列表中提取活跃待复习卡片（含旧版 SM-2 自举）与未学新卡数量
fn prepare_card_pool(
    cards: &[MemoryCard],
    today: NaiveDate,
    deck_filter: Option<&str>,
) -> (Vec<SimCard>, usize) {
    let mut active = Vec::new();
    let mut new_count = 0usize;

    for card in cards {
        if let Some(target_deck) = deck_filter {
            if card.deck_id != target_deck {
                continue;
            }
        }

        let is_new = card.status == MasteryStatus::New
            && card.stability <= 0.0
            && card.repetitions == 0
            && card.next_review.is_none();
        if is_new {
            new_count += 1;
            continue;
        }

        // 平滑自举旧版 SM-2 卡片
        let (s, d) = if card.stability > 0.0 {
            (card.stability.max(0.1), card.difficulty.clamp(1.0, 10.0))
        } else {
            let boot_s = (card.interval.max(1) as f64).max(0.5);
            let boot_d = (10.0 - ((card.ease_factor as f64 - 1.3) * 4.0)).clamp(1.0, 10.0);
            (boot_s, boot_d)
        };

        let due_offset = card
            .next_review
            .as_deref()
            .and_then(|nr| NaiveDate::parse_from_str(nr, "%Y-%m-%d").ok())
            .map(|due_date| (due_date - today).num_days().max(0) as usize)
            .unwrap_or(0);

        let due_date = today + Duration::days(due_offset as i64);
        let elapsed_at_due = card
            .last_review
            .as_deref()
            .and_then(|lr| NaiveDate::parse_from_str(lr, "%Y-%m-%d").ok())
            .map(|prev| (due_date - prev).num_days().max(1) as u32)
            .unwrap_or_else(|| card.scheduled_days.max(card.interval).max(1));

        active.push(SimCard {
            due_day: due_offset,
            elapsed_at_due,
            stability: s,
            difficulty: d,
        });
    }

    (active, new_count)
}

/// 将连续的 (stability, difficulty, elapsed) 量化至紧凑确定性队列桶，避免 90 天模拟指数爆炸
fn quantize_bucket(stability: f64, difficulty: f64, elapsed: u32) -> (i32, i32, u32) {
    let s_bin = (stability.max(0.1).ln() * 8.0).round() as i32;
    let d_bin = (difficulty.clamp(1.0, 10.0) * 2.0).round() as i32;
    let e_bin = if elapsed <= 14 {
        elapsed
    } else {
        ((elapsed as f64) / 2.0).round() as u32 * 2
    };
    (s_bin, d_bin, e_bin)
}

#[derive(Debug, Clone, Copy)]
struct CohortAcc {
    weight: f64,
    weighted_s: f64,
    weighted_d: f64,
    weighted_elapsed: f64,
}

impl CohortAcc {
    fn add(&mut self, weight: f64, s: f64, d: f64, elapsed: f64) {
        self.weight += weight;
        self.weighted_s += weight * s;
        self.weighted_d += weight * d;
        self.weighted_elapsed += weight * elapsed;
    }
}

struct DetSimResult {
    reviews: Vec<f64>,
    new_cards: Vec<f64>,
    lapses: Vec<f64>,
}

/// 确定性期望队列传播引擎（无随机波动，支持毫秒级 30/90 天预测与新卡上限二分求解）
fn run_deterministic_sim(
    active: &[SimCard],
    available_new: usize,
    horizon: usize,
    daily_new_budget: usize,
    assume_infinite_new: bool,
    params: &FsrsParams,
) -> DetSimResult {
    let mut schedule: Vec<BTreeMap<(i32, i32, u32), CohortAcc>> = vec![BTreeMap::new(); horizon];

    for c in active {
        if c.due_day < horizon {
            let key = quantize_bucket(c.stability, c.difficulty, c.elapsed_at_due);
            schedule[c.due_day]
                .entry(key)
                .and_modify(|acc| acc.add(1.0, c.stability, c.difficulty, c.elapsed_at_due as f64))
                .or_insert(CohortAcc {
                    weight: 1.0,
                    weighted_s: c.stability,
                    weighted_d: c.difficulty,
                    weighted_elapsed: c.elapsed_at_due as f64,
                });
        }
    }

    let mut reviews = vec![0.0; horizon];
    let mut new_cards = vec![0.0; horizon];
    let mut lapses = vec![0.0; horizon];
    let mut remaining_new = available_new;

    // 新卡首次学习按常见评分分布映射（Again 10%, Hard 15%, Good 65%, Easy 10%）
    let init_outcomes = [
        (ReviewGrade::Again, 0.10_f64),
        (ReviewGrade::Hard, 0.15_f64),
        (ReviewGrade::Good, 0.65_f64),
        (ReviewGrade::Easy, 0.10_f64),
    ];

    for day in 0..horizon {
        // 1. 取出今日全部到期队列并按 FSRS-5 概率转移至未来日期
        let buckets = std::mem::take(&mut schedule[day]);
        let mut day_reviews = 0.0;
        let mut day_lapses = 0.0;

        for acc in buckets.values() {
            if acc.weight <= 1e-9 {
                continue;
            }
            let w = acc.weight;
            let s = (acc.weighted_s / w).max(0.1);
            let d = (acc.weighted_d / w).clamp(1.0, 10.0);
            let elapsed = (acc.weighted_elapsed / w).max(1.0);

            day_reviews += w;
            let r = forgetting_curve(elapsed, s);
            let p_lapse = (1.0 - r).clamp(0.0, 1.0);
            let p_recall = r.clamp(0.0, 1.0);
            day_lapses += w * p_lapse;

            // 回忆成功分支（按 Good 典型推进）
            let w_pass = w * p_recall;
            if w_pass > 1e-7 {
                let next_d = next_difficulty(params, d, ReviewGrade::Good);
                let next_s = next_recall_stability(params, next_d, s, r, ReviewGrade::Good);
                let ivl = next_interval(next_s, params.request_retention, params.maximum_interval) as usize;
                let target_day = day + ivl.max(1);
                if target_day < horizon {
                    let k = quantize_bucket(next_s, next_d, ivl.max(1) as u32);
                    schedule[target_day]
                        .entry(k)
                        .and_modify(|dst| dst.add(w_pass, next_s, next_d, ivl.max(1) as f64))
                        .or_insert(CohortAcc {
                            weight: w_pass,
                            weighted_s: w_pass * next_s,
                            weighted_d: w_pass * next_d,
                            weighted_elapsed: w_pass * (ivl.max(1) as f64),
                        });
                }
            }

            // 遗忘分支（Again：稳定性回落，次日重学）
            let w_fail = w * p_lapse;
            if w_fail > 1e-7 {
                let next_d = next_difficulty(params, d, ReviewGrade::Again);
                let next_s = next_forget_stability(params, next_d, s, r);
                let target_day = day + 1;
                if target_day < horizon {
                    let k = quantize_bucket(next_s, next_d, 1);
                    schedule[target_day]
                        .entry(k)
                        .and_modify(|dst| dst.add(w_fail, next_s, next_d, 1.0))
                        .or_insert(CohortAcc {
                            weight: w_fail,
                            weighted_s: w_fail * next_s,
                            weighted_d: w_fail * next_d,
                            weighted_elapsed: w_fail,
                        });
                }
            }
        }

        // 2. 引入当日新卡预算
        let intro = if assume_infinite_new {
            daily_new_budget
        } else {
            let take = daily_new_budget.min(remaining_new);
            remaining_new -= take;
            take
        };

        if intro > 0 {
            let intro_f = intro as f64;
            new_cards[day] = intro_f;
            for (grade, prob) in init_outcomes {
                let w_init = intro_f * prob;
                let s0 = init_stability(params, grade);
                let d0 = init_difficulty(params, grade);
                let ivl = if grade == ReviewGrade::Again {
                    1usize
                } else if grade == ReviewGrade::Hard {
                    (next_interval(s0, params.request_retention, params.maximum_interval) as usize).clamp(1, 2)
                } else if grade == ReviewGrade::Easy {
                    (next_interval(s0, params.request_retention, params.maximum_interval) as usize).max(4)
                } else {
                    (next_interval(s0, params.request_retention, params.maximum_interval) as usize).max(1)
                };
                if grade == ReviewGrade::Again {
                    day_lapses += w_init;
                }
                let target_day = day + ivl;
                if target_day < horizon {
                    let k = quantize_bucket(s0, d0, ivl as u32);
                    schedule[target_day]
                        .entry(k)
                        .and_modify(|dst| dst.add(w_init, s0, d0, ivl as f64))
                        .or_insert(CohortAcc {
                            weight: w_init,
                            weighted_s: w_init * s0,
                            weighted_d: w_init * d0,
                            weighted_elapsed: w_init * (ivl as f64),
                        });
                }
            }
        }

        reviews[day] = day_reviews;
        lapses[day] = day_lapses;
    }

    DetSimResult {
        reviews,
        new_cards,
        lapses,
    }
}

fn percentile_sorted(sorted: &[usize], p: f64) -> usize {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p.clamp(0.0, 1.0)).ceil() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

struct McAggResult {
    mean_reviews: Vec<f64>,
    p50_reviews: Vec<usize>,
    p90_reviews: Vec<usize>,
    min_reviews: Vec<usize>,
    max_reviews: Vec<usize>,
    mean_new: Vec<f64>,
    mean_lapses: Vec<f64>,
}

struct McSimOptions<'a> {
    horizon: usize,
    daily_new_budget: usize,
    assume_infinite_new: bool,
    params: &'a FsrsParams,
    trials: usize,
    seed: u64,
}

/// 蒙特卡洛随机演进引擎：运行 `trials` 轮独立卡片轨迹模拟，量化 p50 / p90 拥堵尾部风险
fn run_monte_carlo_sim(
    active: &[SimCard],
    available_new: usize,
    opts: &McSimOptions<'_>,
) -> McAggResult {
    let horizon = opts.horizon;
    let daily_new_budget = opts.daily_new_budget;
    let assume_infinite_new = opts.assume_infinite_new;
    let params = opts.params;
    let eff_trials = opts.trials.max(1);
    let seed = opts.seed;
    let mut rev_samples: Vec<Vec<usize>> = (0..horizon).map(|_| Vec::with_capacity(eff_trials)).collect();
    let mut new_sums = vec![0.0_f64; horizon];
    let mut lapse_sums = vec![0.0_f64; horizon];

    for t_idx in 0..eff_trials {
        let mut rng = SplitMix64::new(seed.wrapping_add((t_idx as u64).wrapping_mul(0xD1B5_4A32_D192_ED03)));
        let mut buckets: Vec<Vec<SimCard>> = vec![Vec::new(); horizon];
        for c in active {
            if c.due_day < horizon {
                buckets[c.due_day].push(*c);
            }
        }
        let mut remaining_new = available_new;

        for day in 0..horizon {
            let due_today = std::mem::take(&mut buckets[day]);
            let mut rev_cnt = 0usize;
            let mut lapse_cnt = 0usize;

            for card in due_today {
                rev_cnt += 1;
                let r = forgetting_curve(card.elapsed_at_due as f64, card.stability);
                let u = rng.next_f64();
                let grade = if u > r {
                    lapse_cnt += 1;
                    ReviewGrade::Again
                } else {
                    let g_u = rng.next_f64();
                    if g_u < 0.12 {
                        ReviewGrade::Hard
                    } else if g_u < 0.85 {
                        ReviewGrade::Good
                    } else {
                        ReviewGrade::Easy
                    }
                };

                let next_d = next_difficulty(params, card.difficulty, grade);
                let (next_s, ivl) = if grade == ReviewGrade::Again {
                    (next_forget_stability(params, next_d, card.stability, r), 1usize)
                } else {
                    let ns = next_recall_stability(params, next_d, card.stability, r, grade);
                    let days = next_interval(ns, params.request_retention, params.maximum_interval) as usize;
                    (ns, days.max(1))
                };

                let target_day = day + ivl;
                if target_day < horizon {
                    buckets[target_day].push(SimCard {
                        due_day: target_day,
                        elapsed_at_due: ivl as u32,
                        stability: next_s,
                        difficulty: next_d,
                    });
                }
            }

            let intro = if assume_infinite_new {
                daily_new_budget
            } else {
                let take = daily_new_budget.min(remaining_new);
                remaining_new -= take;
                take
            };

            new_sums[day] += intro as f64;
            for _ in 0..intro {
                let u = rng.next_f64();
                let grade = if u < 0.10 {
                    lapse_cnt += 1;
                    ReviewGrade::Again
                } else if u < 0.25 {
                    ReviewGrade::Hard
                } else if u < 0.90 {
                    ReviewGrade::Good
                } else {
                    ReviewGrade::Easy
                };
                let s0 = init_stability(params, grade);
                let d0 = init_difficulty(params, grade);
                let ivl = if grade == ReviewGrade::Again {
                    1usize
                } else if grade == ReviewGrade::Hard {
                    (next_interval(s0, params.request_retention, params.maximum_interval) as usize).clamp(1, 2)
                } else if grade == ReviewGrade::Easy {
                    (next_interval(s0, params.request_retention, params.maximum_interval) as usize).max(4)
                } else {
                    (next_interval(s0, params.request_retention, params.maximum_interval) as usize).max(1)
                };
                let target_day = day + ivl;
                if target_day < horizon {
                    buckets[target_day].push(SimCard {
                        due_day: target_day,
                        elapsed_at_due: ivl as u32,
                        stability: s0,
                        difficulty: d0,
                    });
                }
            }

            rev_samples[day].push(rev_cnt);
            lapse_sums[day] += lapse_cnt as f64;
        }
    }

    let mut mean_reviews = Vec::with_capacity(horizon);
    let mut p50_reviews = Vec::with_capacity(horizon);
    let mut p90_reviews = Vec::with_capacity(horizon);
    let mut min_reviews = Vec::with_capacity(horizon);
    let mut max_reviews = Vec::with_capacity(horizon);
    let mut mean_new = Vec::with_capacity(horizon);
    let mut mean_lapses = Vec::with_capacity(horizon);

    for day in 0..horizon {
        let mut s = std::mem::take(&mut rev_samples[day]);
        s.sort_unstable();
        let sum: usize = s.iter().sum();
        mean_reviews.push(sum as f64 / eff_trials as f64);
        p50_reviews.push(percentile_sorted(&s, 0.50));
        p90_reviews.push(percentile_sorted(&s, 0.90));
        min_reviews.push(*s.first().unwrap_or(&0));
        max_reviews.push(*s.last().unwrap_or(&0));
        mean_new.push(new_sums[day] / eff_trials as f64);
        mean_lapses.push(lapse_sums[day] / eff_trials as f64);
    }

    McAggResult {
        mean_reviews,
        p50_reviews,
        p90_reviews,
        min_reviews,
        max_reviews,
        mean_new,
        mean_lapses,
    }
}

/// 估算在当前目标保留率 R 下，每新增 1 张新卡在 90 天稳态周期内带来的平均每日复习倍率
fn estimate_steady_state_reviews_per_new_card(params: &FsrsParams) -> f64 {
    let horizon = 90usize;
    let sim = run_deterministic_sim(&[], 0, horizon, 10, true, params);
    let tail_start = 60usize;
    let tail_avg = sim.reviews[tail_start..].iter().sum::<f64>() / (horizon - tail_start) as f64;
    round2((tail_avg / 10.0).max(0.1))
}

/// 通过二分搜索求解满足未来窗口内日峰值总负荷不超过 `daily_review_cap_warning` 的最大建议每日新卡上限
pub fn recommend_daily_new_cap(
    cards: &[MemoryCard],
    today: NaiveDate,
    config: &ForecastConfig,
) -> usize {
    let horizon = config.horizon_days.clamp(1, 365) as usize;
    let params = config.effective_params();
    let (active, new_avail) = prepare_card_pool(cards, today, config.deck_id.as_deref());
    let cap = config.daily_review_cap_warning as f64;
    let search_hi = config.daily_new_cards.max(200);

    let peak_load_for = |budget: usize| -> f64 {
        // 建议新卡上限按持续引入（steady-state）评估，避免因卡组暂空而高估上限
        let sim = run_deterministic_sim(&active, new_avail, horizon, budget, true, &params);
        sim.reviews
            .iter()
            .zip(sim.new_cards.iter())
            .map(|(r, n)| r + n)
            .fold(0.0_f64, f64::max)
    };

    if peak_load_for(0) > cap {
        return 0;
    }

    let mut lo = 0usize;
    let mut hi = search_hi;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if peak_load_for(mid) <= cap {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// 执行 30/90 天复习负荷预测并生成拥堵预警与建议新卡上限
pub fn forecast_workload(
    cards: &[MemoryCard],
    today: NaiveDate,
    config: &ForecastConfig,
) -> WorkloadForecastReport {
    let horizon_days = config.horizon_days.clamp(1, 365);
    let horizon = horizon_days as usize;
    let params = config.effective_params();
    let (active, new_avail) = prepare_card_pool(cards, today, config.deck_id.as_deref());

    let (mode_label, daily_points): (String, Vec<DailyWorkloadPoint>) = match config.mode {
        ForecastMode::Deterministic => {
            let det = run_deterministic_sim(
                &active,
                new_avail,
                horizon,
                config.daily_new_cards,
                config.assume_infinite_new_pool,
                &params,
            );
            let pts = (0..horizon)
                .map(|day| {
                    let rev = det.reviews[day];
                    let nw = det.new_cards[day];
                    let lap = det.lapses[day];
                    let total = rev + nw;
                    let rounded = rev.round() as usize;
                    let congested = total.round() as usize > config.daily_review_cap_warning;
                    DailyWorkloadPoint {
                        day_index: day as u32,
                        date: (today + Duration::days(day as i64))
                            .format("%Y-%m-%d")
                            .to_string(),
                        expected_reviews: round2(rev),
                        p50_reviews: rounded,
                        p90_reviews: rounded,
                        min_reviews: rounded,
                        max_reviews: rounded,
                        expected_new: round2(nw),
                        expected_lapses: round2(lap),
                        total_load: round2(total),
                        congested,
                    }
                })
                .collect();
            ("deterministic".to_string(), pts)
        }
        ForecastMode::MonteCarlo { trials, seed } => {
            let mc_opts = McSimOptions {
                horizon,
                daily_new_budget: config.daily_new_cards,
                assume_infinite_new: config.assume_infinite_new_pool,
                params: &params,
                trials,
                seed,
            };
            let mc = run_monte_carlo_sim(&active, new_avail, &mc_opts);
            let pts = (0..horizon)
                .map(|day| {
                    let rev = mc.mean_reviews[day];
                    let nw = mc.mean_new[day];
                    let lap = mc.mean_lapses[day];
                    let total = rev + nw;
                    let p90_total = mc.p90_reviews[day] + nw.round() as usize;
                    let congested = p90_total > config.daily_review_cap_warning;
                    DailyWorkloadPoint {
                        day_index: day as u32,
                        date: (today + Duration::days(day as i64))
                            .format("%Y-%m-%d")
                            .to_string(),
                        expected_reviews: round2(rev),
                        p50_reviews: mc.p50_reviews[day],
                        p90_reviews: mc.p90_reviews[day],
                        min_reviews: mc.min_reviews[day],
                        max_reviews: mc.max_reviews[day],
                        expected_new: round2(nw),
                        expected_lapses: round2(lap),
                        total_load: round2(total),
                        congested,
                    }
                })
                .collect();
            (format!("monte_carlo({}x)", trials.max(1)), pts)
        }
    };

    let total_expected_reviews: f64 = daily_points.iter().map(|p| p.expected_reviews).sum();
    let total_expected_new: f64 = daily_points.iter().map(|p| p.expected_new).sum();
    let total_expected_lapses: f64 = daily_points.iter().map(|p| p.expected_lapses).sum();
    let average_daily_reviews = total_expected_reviews / horizon as f64;

    let mut peak_idx = 0usize;
    let mut peak_val = -1.0_f64;
    let mut peak_p90 = 0usize;
    let mut congestion_alerts = Vec::new();
    let cap_f = config.daily_review_cap_warning.max(1) as f64;

    for (idx, pt) in daily_points.iter().enumerate() {
        if pt.expected_reviews > peak_val {
            peak_val = pt.expected_reviews;
            peak_idx = idx;
        }
        if pt.p90_reviews > peak_p90 {
            peak_p90 = pt.p90_reviews;
        }
        if pt.congested {
            let projected_total = pt.total_load.round() as usize;
            let p90_total = pt.p90_reviews + pt.expected_new.round() as usize;
            let ratio = (p90_total.max(projected_total) as f64) / cap_f;
            let severity = if ratio >= 1.35 {
                "critical".to_string()
            } else {
                "warning".to_string()
            };
            congestion_alerts.push(CongestionAlert {
                day_index: pt.day_index,
                date: pt.date.clone(),
                projected_reviews: projected_total,
                p90_reviews: p90_total,
                cap_threshold: config.daily_review_cap_warning,
                overload_ratio: round2(ratio),
                severity,
            });
        }
    }

    let recommended_cap = recommend_daily_new_cap(cards, today, config);
    let rev_per_new = estimate_steady_state_reviews_per_new_card(&params);

    WorkloadForecastReport {
        horizon_days,
        mode: mode_label,
        target_retention: params.request_retention,
        daily_new_cards: config.daily_new_cards,
        daily_review_cap_warning: config.daily_review_cap_warning,
        active_cards_count: active.len(),
        new_cards_available: new_avail,
        total_expected_reviews: round2(total_expected_reviews),
        total_expected_new: round2(total_expected_new),
        total_expected_lapses: round2(total_expected_lapses),
        average_daily_reviews: round2(average_daily_reviews),
        peak_day_index: daily_points.get(peak_idx).map(|p| p.day_index).unwrap_or(0),
        peak_day_date: daily_points
            .get(peak_idx)
            .map(|p| p.date.clone())
            .unwrap_or_else(|| today.format("%Y-%m-%d").to_string()),
        peak_expected_reviews: round2(peak_val.max(0.0)),
        peak_p90_reviews: peak_p90,
        congestion_days_count: congestion_alerts.len(),
        congestion_alerts,
        recommended_daily_new_cap: recommended_cap,
        estimated_reviews_per_new_card: rev_per_new,
        daily_points,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::CardKind;

    fn make_active_card(id: &str, deck: &str, stability: f64, difficulty: f64, last_review: &str, next_review: &str) -> MemoryCard {
        MemoryCard {
            id: id.into(),
            deck_id: deck.into(),
            group_name: "G1".into(),
            kind: CardKind::Vocab,
            front: id.into(),
            back: "def".into(),
            pos: None,
            phonetic: None,
            note: None,
            tags: vec![],
            starred: false,
            status: MasteryStatus::Review,
            interval: stability.round().max(1.0) as u32,
            ease_factor: 2.5,
            repetitions: 3,
            next_review: Some(next_review.into()),
            stability,
            difficulty,
            elapsed_days: 0,
            scheduled_days: stability.round().max(1.0) as u32,
            retrievability: 0.9,
            lapses: 0,
            last_review: Some(last_review.into()),
        }
    }

    fn make_new_card(id: &str, deck: &str) -> MemoryCard {
        MemoryCard {
            id: id.into(),
            deck_id: deck.into(),
            group_name: "G1".into(),
            kind: CardKind::Vocab,
            front: id.into(),
            back: "def".into(),
            pos: None,
            phonetic: None,
            note: None,
            tags: vec![],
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
    fn deterministic_30d_and_90d_forecast_tracks_retention_and_new_card_budget() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let mut cards = Vec::new();
        for i in 0..40 {
            cards.push(make_active_card(
                &format!("act-{i}"),
                "cet6",
                5.0 + (i % 10) as f64,
                5.0,
                "2026-12-15",
                &format!("2026-12-{:02}", 20 + (i % 8)),
            ));
        }
        for i in 0..300 {
            cards.push(make_new_card(&format!("new-{i}"), "cet6"));
        }

        let cfg_30 = ForecastConfig {
            horizon_days: 30,
            daily_new_cards: 10,
            target_retention: 0.90,
            daily_review_cap_warning: 150,
            mode: ForecastMode::Deterministic,
            ..ForecastConfig::days_30()
        };
        let rep_30 = forecast_workload(&cards, today, &cfg_30);
        assert_eq!(rep_30.horizon_days, 30);
        assert_eq!(rep_30.daily_points.len(), 30);
        assert_eq!(rep_30.active_cards_count, 40);
        assert_eq!(rep_30.new_cards_available, 300);
        assert!((rep_30.total_expected_new - 300.0).abs() < 1e-6);
        assert!(rep_30.total_expected_reviews > 100.0);

        // Higher target retention (0.95 vs 0.85) must yield strictly higher 90-day review workload
        let cfg_85 = ForecastConfig {
            horizon_days: 90,
            daily_new_cards: 15,
            target_retention: 0.85,
            assume_infinite_new_pool: true,
            ..ForecastConfig::days_90()
        };
        let cfg_95 = ForecastConfig {
            target_retention: 0.95,
            ..cfg_85.clone()
        };
        let rep_85 = forecast_workload(&cards, today, &cfg_85);
        let rep_95 = forecast_workload(&cards, today, &cfg_95);
        assert_eq!(rep_95.daily_points.len(), 90);
        assert!(
            rep_95.total_expected_reviews > rep_85.total_expected_reviews * 1.2,
            "95% retention load ({}) should substantially exceed 85% load ({})",
            rep_95.total_expected_reviews,
            rep_85.total_expected_reviews
        );
    }

    #[test]
    fn monte_carlo_is_reproducible_and_aligns_with_deterministic_expectation() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let cards: Vec<MemoryCard> = (0..60)
            .map(|i| {
                make_active_card(
                    &format!("c-{i}"),
                    "tech",
                    4.0 + (i % 6) as f64,
                    5.5,
                    "2026-12-16",
                    &format!("2026-12-{:02}", 20 + (i % 5)),
                )
            })
            .collect();

        let cfg_det = ForecastConfig {
            horizon_days: 30,
            daily_new_cards: 10,
            target_retention: 0.90,
            assume_infinite_new_pool: true,
            mode: ForecastMode::Deterministic,
            ..ForecastConfig::days_30()
        };
        let cfg_mc = ForecastConfig {
            mode: ForecastMode::MonteCarlo { trials: 120, seed: 42 },
            ..cfg_det.clone()
        };

        let det = forecast_workload(&cards, today, &cfg_det);
        let mc_a = forecast_workload(&cards, today, &cfg_mc);
        let mc_b = forecast_workload(&cards, today, &cfg_mc);

        // Exact seed reproducibility
        assert_eq!(mc_a.total_expected_reviews, mc_b.total_expected_reviews);
        assert_eq!(mc_a.peak_p90_reviews, mc_b.peak_p90_reviews);

        // Percentile ordering invariant: min <= p50 <= p90 <= max on every day
        for pt in &mc_a.daily_points {
            assert!(pt.min_reviews <= pt.p50_reviews);
            assert!(pt.p50_reviews <= pt.p90_reviews);
            assert!(pt.p90_reviews <= pt.max_reviews);
        }

        // Monte Carlo total expected reviews stays close to deterministic expectation (within 15%)
        let rel_diff = (mc_a.total_expected_reviews - det.total_expected_reviews).abs()
            / det.total_expected_reviews.max(1.0);
        assert!(
            rel_diff < 0.15,
            "MC mean ({}) diverged too far from deterministic ({}): rel_diff={:.3}",
            mc_a.total_expected_reviews,
            det.total_expected_reviews,
            rel_diff
        );
    }

    #[test]
    fn congestion_alert_and_recommended_daily_new_cap_enforce_ceiling() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let mut cards = Vec::new();
        // 50 cards all due on Day 0 -> creates an immediate backlog spike
        for i in 0..50 {
            cards.push(make_active_card(
                &format!("due-{i}"),
                "cet6",
                3.0,
                6.0,
                "2026-12-17",
                "2026-12-20",
            ));
        }

        let overloaded_cfg = ForecastConfig {
            horizon_days: 30,
            daily_new_cards: 40,
            target_retention: 0.90,
            daily_review_cap_warning: 80,
            assume_infinite_new_pool: true,
            mode: ForecastMode::Deterministic,
            ..ForecastConfig::days_30()
        };
        let rep = forecast_workload(&cards, today, &overloaded_cfg);
        assert!(rep.congestion_days_count > 0);
        assert!(!rep.congestion_alerts.is_empty());
        assert!(rep.recommended_daily_new_cap < overloaded_cfg.daily_new_cards);

        // Re-running with the recommended cap must keep every day <= cap!
        let safe_cfg = ForecastConfig {
            daily_new_cards: rep.recommended_daily_new_cap,
            ..overloaded_cfg
        };
        let safe_rep = forecast_workload(&cards, today, &safe_cfg);
        assert_eq!(
            safe_rep.congestion_days_count, 0,
            "recommended cap {} still had {} congested days",
            rep.recommended_daily_new_cap, safe_rep.congestion_days_count
        );
    }

    #[test]
    fn deck_filtering_and_legacy_sm2_bootstrap_work_cleanly() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        // Legacy SM-2 card with stability == 0, interval == 5, repetitions == 2
        let mut legacy = make_new_card("legacy-1", "deck-a");
        legacy.status = MasteryStatus::Review;
        legacy.interval = 5;
        legacy.repetitions = 2;
        legacy.ease_factor = 2.3;
        legacy.next_review = Some("2026-12-21".into());
        legacy.last_review = Some("2026-12-16".into());

        let other = make_active_card("other-1", "deck-b", 6.0, 5.0, "2026-12-15", "2026-12-20");

        let cfg = ForecastConfig {
            horizon_days: 30,
            daily_new_cards: 0,
            deck_id: Some("deck-a".into()),
            ..ForecastConfig::days_30()
        };
        let rep = forecast_workload(&[legacy, other], today, &cfg);
        assert_eq!(rep.active_cards_count, 1);
        assert_eq!(rep.new_cards_available, 0);
        // Legacy card due on Day 1 (2026-12-21)
        assert!((rep.daily_points[1].expected_reviews - 1.0).abs() < 1e-6);
        assert!(rep.estimated_reviews_per_new_card > 0.5);
    }
}
