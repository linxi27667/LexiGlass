//! 学习分析与 365 天热力图引擎
//!
//! 统计每日复习流水、365 天 GitHub 风格学习热力图、连续打卡天数（当前/最长）、
//! 各卡组掌握度分布、总体与近 30 天记忆保持率、以及未来 7 天待复习工作量预测。

use crate::models::{AppStateData, MasteryStatus, ReviewLogEntry, SchedulerKind};
use chrono::{Duration, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeatmapDay {
    pub date: String,
    pub count: u32,
    pub level: u8, // 0..=4 强度分级
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeckMasteryStat {
    pub deck_id: String,
    pub deck_name: String,
    pub total: usize,
    pub new_count: usize,
    pub learning_count: usize,
    pub review_count: usize,
    pub mastered_count: usize,
    pub due_today: usize,
    pub mastery_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForecastDay {
    pub date: String,
    pub due_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudyAnalytics {
    pub scheduler: SchedulerKind,
    pub total_reviews: u32,
    pub today_reviews: u32,
    pub current_streak: u32,
    pub longest_streak: u32,
    pub retention_rate: f64,
    pub retention_30d: f64,
    pub due_today_total: usize,
    pub heatmap_365: Vec<HeatmapDay>,
    pub deck_mastery: Vec<DeckMasteryStat>,
    pub forecast_7d: Vec<ForecastDay>,
}

fn intensity_level(count: u32) -> u8 {
    match count {
        0 => 0,
        1..=4 => 1,
        5..=14 => 2,
        15..=29 => 3,
        _ => 4,
    }
}

/// 记入一条复习流水并同步刷新今日计数与连续打卡天数
pub fn record_review_event(
    state: &mut AppStateData,
    card_id: &str,
    deck_id: &str,
    grade: u8,
    today: NaiveDate,
) {
    record_review_event_with_telemetry(state, card_id, deck_id, grade, today, None, None);
}

/// 记入含 FSRS 预测可提取概率与间隔天数的复习流水（驱动保留率校准）
pub fn record_review_event_with_telemetry(
    state: &mut AppStateData,
    card_id: &str,
    deck_id: &str,
    grade: u8,
    today: NaiveDate,
    predicted_retrievability: Option<f64>,
    elapsed_days: Option<u32>,
) {
    let today_str = today.format("%Y-%m-%d").to_string();
    if state.last_study_date != today_str {
        state.daily_reviewed_count = 0;
        state.last_study_date = today_str.clone();
    }
    state.daily_reviewed_count += 1;
    state.review_logs.push(ReviewLogEntry {
        date: today_str,
        card_id: card_id.to_string(),
        deck_id: deck_id.to_string(),
        grade,
        scheduler: state.scheduler,
        predicted_retrievability,
        elapsed_days,
    });
    let (curr, _) = compute_streaks(&state.review_logs, today);
    state.streak_days = curr.max(1);
}

/// 计算当前连续学习天数与历史最长连续学习天数
pub fn compute_streaks(logs: &[ReviewLogEntry], today: NaiveDate) -> (u32, u32) {
    let mut active_dates: HashSet<NaiveDate> = HashSet::new();
    for log in logs {
        if let Ok(d) = NaiveDate::parse_from_str(&log.date, "%Y-%m-%d") {
            active_dates.insert(d);
        }
    }
    if active_dates.is_empty() {
        return (0, 0);
    }

    // 当前连续天数：如果今天还没学但昨天学了，连续记录仍保持（允许今日内续上）
    let mut anchor = today;
    if !active_dates.contains(&today) {
        let yesterday = today - Duration::days(1);
        if active_dates.contains(&yesterday) {
            anchor = yesterday;
        } else {
            // 当前已断签，仅计算历史最长
            let longest = compute_longest_streak(&active_dates);
            return (0, longest);
        }
    }

    let mut current_streak = 0u32;
    let mut cursor = anchor;
    while active_dates.contains(&cursor) {
        current_streak += 1;
        cursor -= Duration::days(1);
    }

    let longest = compute_longest_streak(&active_dates);
    (current_streak, longest)
}

fn compute_longest_streak(dates: &HashSet<NaiveDate>) -> u32 {
    let mut sorted: Vec<NaiveDate> = dates.iter().copied().collect();
    sorted.sort();
    let mut longest = 0u32;
    let mut run = 0u32;
    let mut prev: Option<NaiveDate> = None;

    for d in sorted {
        if let Some(p) = prev {
            if (d - p).num_days() == 1 {
                run += 1;
            } else {
                run = 1;
            }
        } else {
            run = 1;
        }
        longest = longest.max(run);
        prev = Some(d);
    }
    longest
}

pub fn compute_study_analytics(state: &AppStateData, today: NaiveDate) -> StudyAnalytics {
    let mut daily_counts: BTreeMap<NaiveDate, u32> = BTreeMap::new();
    let mut total_good_or_easy = 0u32;
    let mut recent30_total = 0u32;
    let mut recent30_pass = 0u32;
    let cutoff_30 = today - Duration::days(29);

    for log in &state.review_logs {
        if let Ok(d) = NaiveDate::parse_from_str(&log.date, "%Y-%m-%d") {
            *daily_counts.entry(d).or_insert(0) += 1;
            let passed = log.grade >= 3;
            if passed {
                total_good_or_easy += 1;
            }
            if d >= cutoff_30 && d <= today {
                recent30_total += 1;
                if passed {
                    recent30_pass += 1;
                }
            }
        }
    }

    // 精确构建 365 天日历热力图序列（以 today 结尾）
    let mut heatmap_365 = Vec::with_capacity(365);
    for offset in (0..365).rev() {
        let day = today - Duration::days(offset);
        let cnt = *daily_counts.get(&day).unwrap_or(&0);
        heatmap_365.push(HeatmapDay {
            date: day.format("%Y-%m-%d").to_string(),
            count: cnt,
            level: intensity_level(cnt),
        });
    }

    let (current_streak, longest_streak) = compute_streaks(&state.review_logs, today);
    let total_reviews = state.review_logs.len() as u32;
    let today_reviews = *daily_counts.get(&today).unwrap_or(&0);

    let retention_rate = if total_reviews > 0 {
        ((total_good_or_easy as f64 / total_reviews as f64) * 1000.0).round() / 10.0
    } else {
        100.0
    };
    let retention_30d = if recent30_total > 0 {
        ((recent30_pass as f64 / recent30_total as f64) * 1000.0).round() / 10.0
    } else {
        retention_rate
    };

    // 未来 7 天工作量预测（含逾期未复习卡片合并至 Day 0）
    let mut forecast_buckets = [0usize; 7];
    let mut due_by_deck: HashMap<&str, usize> = HashMap::new();

    for card in &state.cards {
        if let Some(ref nr) = card.next_review {
            if let Ok(due_date) = NaiveDate::parse_from_str(nr, "%Y-%m-%d") {
                let diff = (due_date - today).num_days();
                if diff <= 0 {
                    forecast_buckets[0] += 1;
                    *due_by_deck.entry(card.deck_id.as_str()).or_insert(0) += 1;
                } else if diff < 7 {
                    forecast_buckets[diff as usize] += 1;
                }
            }
        } else if card.status == MasteryStatus::Learning {
            forecast_buckets[0] += 1;
            *due_by_deck.entry(card.deck_id.as_str()).or_insert(0) += 1;
        }
    }

    let forecast_7d: Vec<ForecastDay> = (0..7)
        .map(|i| ForecastDay {
            date: (today + Duration::days(i as i64)).format("%Y-%m-%d").to_string(),
            due_count: forecast_buckets[i],
        })
        .collect();

    // 各卡组掌握度分布
    let deck_mastery: Vec<DeckMasteryStat> = state
        .decks
        .iter()
        .map(|deck| {
            let cards: Vec<_> = state.cards.iter().filter(|c| c.deck_id == deck.id).collect();
            let total = cards.len();
            let new_count = cards.iter().filter(|c| c.status == MasteryStatus::New).count();
            let learning_count = cards
                .iter()
                .filter(|c| c.status == MasteryStatus::Learning)
                .count();
            let review_count = cards
                .iter()
                .filter(|c| c.status == MasteryStatus::Review)
                .count();
            let mastered_count = cards
                .iter()
                .filter(|c| c.status == MasteryStatus::Mastered)
                .count();
            let due_today = *due_by_deck.get(deck.id.as_str()).unwrap_or(&0);
            let mastery_pct = if total > 0 {
                ((mastered_count as f64 / total as f64) * 1000.0).round() / 10.0
            } else {
                0.0
            };
            DeckMasteryStat {
                deck_id: deck.id.clone(),
                deck_name: deck.name.clone(),
                total,
                new_count,
                learning_count,
                review_count,
                mastered_count,
                due_today,
                mastery_pct,
            }
        })
        .collect();

    StudyAnalytics {
        scheduler: state.scheduler,
        total_reviews,
        today_reviews,
        current_streak,
        longest_streak,
        retention_rate,
        retention_30d,
        due_today_total: forecast_buckets[0],
        heatmap_365,
        deck_mastery,
        forecast_7d,
    }
}

pub fn compute_study_analytics_today(state: &AppStateData) -> StudyAnalytics {
    compute_study_analytics(state, Local::now().date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{CardKind, Deck, MemoryCard};

    fn make_card(id: &str, deck: &str, status: MasteryStatus, next_review: Option<&str>) -> MemoryCard {
        MemoryCard {
            id: id.into(),
            deck_id: deck.into(),
            group_name: "第1组".into(),
            kind: CardKind::Vocab,
            front: id.into(),
            back: "释义".into(),
            pos: None,
            phonetic: None,
            note: None,
            tags: vec![],
            starred: false,
            status,
            interval: 1,
            ease_factor: 2.5,
            repetitions: 1,
            next_review: next_review.map(|s| s.to_string()),
            stability: 3.0,
            difficulty: 5.0,
            elapsed_days: 0,
            scheduled_days: 1,
            retrievability: 0.9,
            lapses: 0,
            last_review: None,
        }
    }

    #[test]
    fn streaks_heatmap_retention_and_forecast_compute_accurately() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let state = AppStateData {
            decks: vec![Deck {
                id: "cet6-core".into(),
                name: "CET-6".into(),
                subtitle: "".into(),
                icon: "🎓".into(),
                category: "vocab".into(),
            }],
            cards: vec![
                make_card("c1", "cet6-core", MasteryStatus::Mastered, Some("2026-12-23")),
                make_card("c2", "cet6-core", MasteryStatus::Review, Some("2026-12-20")),
                make_card("c3", "cet6-core", MasteryStatus::Learning, Some("2026-12-18")), // overdue -> day 0
                make_card("c4", "cet6-core", MasteryStatus::New, None),
            ],
            quick_jots: vec![],
            daily_reviewed_count: 2,
            streak_days: 3,
            last_study_date: "2026-12-20".into(),
            obsidian_vault_path: None,
            scheduler: SchedulerKind::Fsrs,
            review_logs: vec![
                // Historical 4-day streak (Dec 10..13)
                ReviewLogEntry { date: "2026-12-10".into(), card_id: "c1".into(), deck_id: "cet6-core".into(), grade: 3, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
                ReviewLogEntry { date: "2026-12-11".into(), card_id: "c1".into(), deck_id: "cet6-core".into(), grade: 4, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
                ReviewLogEntry { date: "2026-12-12".into(), card_id: "c2".into(), deck_id: "cet6-core".into(), grade: 1, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
                ReviewLogEntry { date: "2026-12-13".into(), card_id: "c2".into(), deck_id: "cet6-core".into(), grade: 3, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
                // Gap on Dec 14..17, then current 3-day streak (Dec 18..20)
                ReviewLogEntry { date: "2026-12-18".into(), card_id: "c2".into(), deck_id: "cet6-core".into(), grade: 3, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
                ReviewLogEntry { date: "2026-12-19".into(), card_id: "c2".into(), deck_id: "cet6-core".into(), grade: 4, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
                ReviewLogEntry { date: "2026-12-20".into(), card_id: "c1".into(), deck_id: "cet6-core".into(), grade: 3, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
                ReviewLogEntry { date: "2026-12-20".into(), card_id: "c3".into(), deck_id: "cet6-core".into(), grade: 2, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
            ],
        };

        let analytics = compute_study_analytics(&state, today);
        assert_eq!(analytics.heatmap_365.len(), 365);
        assert_eq!(analytics.heatmap_365.last().unwrap().date, "2026-12-20");
        assert_eq!(analytics.heatmap_365.last().unwrap().count, 2);
        assert_eq!(analytics.current_streak, 3);
        assert_eq!(analytics.longest_streak, 4);
        assert_eq!(analytics.total_reviews, 8);
        assert_eq!(analytics.today_reviews, 2);
        // 6 passed (grade >= 3) out of 8 = 75.0%
        assert!((analytics.retention_rate - 75.0).abs() < 1e-6);

        // Forecast: Day 0 (Dec 20) = c2 + overdue c3 = 2; Day 3 (Dec 23) = c1 = 1
        assert_eq!(analytics.forecast_7d.len(), 7);
        assert_eq!(analytics.forecast_7d[0].due_count, 2);
        assert_eq!(analytics.forecast_7d[3].due_count, 1);
        assert_eq!(analytics.due_today_total, 2);

        // Mastery breakdown
        assert_eq!(analytics.deck_mastery.len(), 1);
        let dm = &analytics.deck_mastery[0];
        assert_eq!(dm.total, 4);
        assert_eq!(dm.mastered_count, 1);
        assert_eq!(dm.mastery_pct, 25.0);
        assert_eq!(dm.due_today, 2);
    }

    #[test]
    fn streaks_preserve_yesterday_and_reset_when_gap_exceeds_one_day() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        // Studied Dec 18 & Dec 19, not yet today -> current streak still 2
        let logs_yesterday = vec![
            ReviewLogEntry { date: "2026-12-18".into(), card_id: "c1".into(), deck_id: "d".into(), grade: 3, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
            ReviewLogEntry { date: "2026-12-19".into(), card_id: "c1".into(), deck_id: "d".into(), grade: 3, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
        ];
        assert_eq!(compute_streaks(&logs_yesterday, today), (2, 2));

        // Last studied Dec 18 (2 days ago) -> current streak 0, longest 2
        let logs_broken = vec![
            ReviewLogEntry { date: "2026-12-17".into(), card_id: "c1".into(), deck_id: "d".into(), grade: 3, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
            ReviewLogEntry { date: "2026-12-18".into(), card_id: "c1".into(), deck_id: "d".into(), grade: 3, scheduler: SchedulerKind::Fsrs, predicted_retrievability: None, elapsed_days: None },
        ];
        assert_eq!(compute_streaks(&logs_broken, today), (0, 2));
    }
}
