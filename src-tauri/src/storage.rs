use crate::analytics::record_review_event_with_telemetry;
use crate::fsrs::{
    apply_fsrs_review_on_date, current_retrievability, preview_fsrs_intervals, FsrsParams,
};
use crate::models::{
    AppStateData, CardKind, Deck, IntervalPreview, MasteryStatus, MemoryCard, QuickJotItem,
    ReviewGrade, SchedulerKind,
};
use crate::obsidian_sync::{parse_obsidian_vocab_markdown, resolve_vault_dir};
use chrono::{Duration, Local, NaiveDate};
use std::fs;
use std::path::{Path, PathBuf};

pub struct StorageEngine {
    pub state_file: PathBuf,
}

impl StorageEngine {
    pub fn new() -> Self {
        let base_dir = dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("LexiGlass");
        let _ = fs::create_dir_all(&base_dir);
        Self {
            state_file: base_dir.join("lexiglass_state.json"),
        }
    }

    pub fn load_or_init(&self) -> AppStateData {
        if let Ok(raw) = fs::read_to_string(&self.state_file) {
            if let Ok(state) = serde_json::from_str::<AppStateData>(&raw) {
                return state;
            }
        }
        let state = Self::default_initial_state();
        let _ = self.save(&state);
        state
    }

    pub fn save(&self, state: &AppStateData) -> Result<(), String> {
        let json = serde_json::to_string_pretty(state)
            .map_err(|e| format!("序列化状态失败: {}", e))?;
        fs::write(&self.state_file, json).map_err(|e| format!("保存状态文件失败: {}", e))
    }

    /// 执行 SM-2 艾宾浩斯记忆间隔更新（指定日期版，便于确定性测试）
    pub fn apply_sm2_review_on_date(card: &mut MemoryCard, grade: ReviewGrade, today: NaiveDate) {
        let quality = grade as u8;
        if quality < 3 {
            if quality == 1 {
                card.lapses += 1;
            }
            card.repetitions = 0;
            card.interval = if quality == 1 { 0 } else { 1 };
            card.status = MasteryStatus::Learning;
        } else {
            card.repetitions += 1;
            card.interval = match card.repetitions {
                1 => 1,
                2 => 3,
                3 => 7,
                _ => ((card.interval as f32) * card.ease_factor).round() as u32,
            };
            card.status = if quality == 4 || card.interval >= 14 {
                MasteryStatus::Mastered
            } else {
                MasteryStatus::Review
            };
        }

        let q = quality as f32;
        card.ease_factor =
            (card.ease_factor + (0.1 - (5.0 - q) * (0.08 + (5.0 - q) * 0.02))).max(1.3);

        card.scheduled_days = card.interval;
        card.last_review = Some(today.format("%Y-%m-%d").to_string());
        let next_date = today + Duration::days(card.interval as i64);
        card.next_review = Some(next_date.format("%Y-%m-%d").to_string());
    }

    /// 执行 SM-2 艾宾浩斯记忆间隔更新
    pub fn apply_sm2_review(card: &mut MemoryCard, grade: ReviewGrade) {
        Self::apply_sm2_review_on_date(card, grade, Local::now().date_naive());
    }

    /// 统一按用户选择的调度器（FSRS-5 或 SM-2）更新卡片并记录每日学习流水
    pub fn apply_review_with_scheduler(
        state: &mut AppStateData,
        card_id: &str,
        grade: ReviewGrade,
        today: NaiveDate,
    ) -> bool {
        let scheduler = state.scheduler;
        let mut reviewed_deck_id: Option<String> = None;
        let mut pred_r: Option<f64> = None;
        let mut elapsed_opt: Option<u32> = None;

        if let Some(card) = state.cards.iter_mut().find(|c| c.id == card_id) {
            if card.stability > 0.0 {
                let (elapsed, r) = current_retrievability(card, today);
                pred_r = Some((r * 10_000.0).round() / 10_000.0);
                elapsed_opt = Some(elapsed);
            }
            match scheduler {
                SchedulerKind::Fsrs => {
                    let params = FsrsParams::default();
                    apply_fsrs_review_on_date(card, grade, today, &params);
                }
                SchedulerKind::Sm2 => {
                    Self::apply_sm2_review_on_date(card, grade, today);
                }
            }
            reviewed_deck_id = Some(card.deck_id.clone());
        }

        if let Some(deck_id) = reviewed_deck_id {
            record_review_event_with_telemetry(
                state,
                card_id,
                &deck_id,
                grade as u8,
                today,
                pred_r,
                elapsed_opt,
            );
            true
        } else {
            false
        }
    }

    /// 无副作用预览当前调度器下四个档位的下次复习间隔天数
    pub fn preview_intervals(
        card: &MemoryCard,
        scheduler: SchedulerKind,
        today: NaiveDate,
    ) -> IntervalPreview {
        match scheduler {
            SchedulerKind::Fsrs => preview_fsrs_intervals(card, today),
            SchedulerKind::Sm2 => {
                let sim = |g: ReviewGrade| -> u32 {
                    let mut clone = card.clone();
                    Self::apply_sm2_review_on_date(&mut clone, g, today);
                    clone.interval
                };
                IntervalPreview {
                    scheduler: SchedulerKind::Sm2,
                    again_days: sim(ReviewGrade::Again),
                    hard_days: sim(ReviewGrade::Hard),
                    good_days: sim(ReviewGrade::Good),
                    easy_days: sim(ReviewGrade::Easy),
                }
            }
        }
    }

    pub fn default_initial_state() -> AppStateData {
        let resolved_vault = resolve_vault_dir(None, None).filter(|p| Path::new(p).is_dir());

        let decks = vec![
            Deck {
                id: "cet6-core".into(),
                name: "CET-6 六级核心必考 1000 词".into(),
                subtitle: "50组全覆盖 · 含真题搭配与亮点词 ★".into(),
                icon: "🎓".into(),
                category: "vocab".into(),
            },
            Deck {
                id: "cet4-core".into(),
                name: "CET-4 四级高频核心词库".into(),
                subtitle: "27组共 528 词 · 夯实基础词汇".into(),
                icon: "📘".into(),
                category: "vocab".into(),
            },
            Deck {
                id: "tech-notes".into(),
                name: "嵌入式 Linux & C语言 & 架构记忆卡".into(),
                subtitle: "记命令、记指针考点、记排障命令".into(),
                icon: "⚡".into(),
                category: "tech".into(),
            },
            Deck {
                id: "quick-jot-deck".into(),
                name: "随手记 · 灵感与生词收件箱".into(),
                subtitle: "大屏角落气泡窗随手录入的词条与笔记".into(),
                icon: "🫧".into(),
                category: "custom".into(),
            },
        ];

        let mut cards = Vec::new();
        if let Some(ref vault_path) = resolved_vault {
            let cet6_md = Path::new(vault_path).join("六级单词.md");
            if cet6_md.exists() {
                if let Ok(mut parsed) =
                    parse_obsidian_vocab_markdown(&cet6_md, "cet6-core", "CET6")
                {
                    cards.append(&mut parsed);
                }
            }
            let cet4_md = Path::new(vault_path).join("四级单词.md");
            if cet4_md.exists() {
                if let Ok(mut parsed) =
                    parse_obsidian_vocab_markdown(&cet4_md, "cet4-core", "CET4")
                {
                    cards.append(&mut parsed);
                }
            }
        }

        // 默认跨领域记忆卡片（「可以记单词，也可以记其他的」）
        cards.push(MemoryCard {
            id: "tech-1".into(),
            deck_id: "tech-notes".into(),
            group_name: "Linux基础".into(),
            kind: CardKind::Snippet,
            front: "Linux 查看端口监听与占用进程命令".into(),
            back: "ss -tulpn | grep <端口号>  或  lsof -i :<端口号>".into(),
            pos: Some("Linux CLI".into()),
            phonetic: Some("运维高频命令".into()),
            note: Some("-t: TCP, -u: UDP, -l: Listening, -p: Process, -n: Numeric port".into()),
            tags: vec!["Linux".into(), "网络排障".into()],
            starred: true,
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
        });

        let quick_jots = vec![
            QuickJotItem {
                id: "jot-1".into(),
                content: "unprecedented".into(),
                translation: "adj. 史无前例的；空前的（六级作文高频首段词）".into(),
                pos: "adj.".into(),
                tag: "#六级生词".into(),
                created_at: Local::now().format("%Y-%m-%d %H:%M").to_string(),
                pinned: true,
                promoted_to_deck: false,
            },
            QuickJotItem {
                id: "jot-2".into(),
                content: "address the climate crisis".into(),
                translation: "熟词僻义：address 作动词表示「着手解决、应对」，而非地址".into(),
                pos: "熟词僻义".into(),
                tag: "#六级熟词僻义".into(),
                created_at: Local::now().format("%Y-%m-%d %H:%M").to_string(),
                pinned: true,
                promoted_to_deck: false,
            },
        ];

        AppStateData {
            decks,
            cards,
            quick_jots,
            daily_reviewed_count: 0,
            streak_days: 1,
            last_study_date: Local::now().format("%Y-%m-%d").to_string(),
            obsidian_vault_path: resolved_vault,
            scheduler: SchedulerKind::Fsrs,
            review_logs: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obsidian_sync::{TEST_ENV_LOCK, VAULT_DIR_ENV_VAR};

    fn make_sample_card() -> MemoryCard {
        MemoryCard {
            id: "test-card-1".into(),
            deck_id: "cet6-core".into(),
            group_name: "第1组".into(),
            kind: CardKind::Vocab,
            front: "resilient".into(),
            back: "有弹性的；能迅速恢复的".into(),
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
    fn apply_sm2_review_progresses_and_resets_correctly() {
        let mut card = make_sample_card();

        // Rep 1: Good -> interval 1, Review
        StorageEngine::apply_sm2_review(&mut card, ReviewGrade::Good);
        assert_eq!(card.repetitions, 1);
        assert_eq!(card.interval, 1);
        assert_eq!(card.status, MasteryStatus::Review);
        assert!(card.next_review.is_some());

        // Rep 2: Good -> interval 3, Review
        StorageEngine::apply_sm2_review(&mut card, ReviewGrade::Good);
        assert_eq!(card.repetitions, 2);
        assert_eq!(card.interval, 3);
        assert_eq!(card.status, MasteryStatus::Review);

        // Rep 3: Good -> interval 7, Review
        StorageEngine::apply_sm2_review(&mut card, ReviewGrade::Good);
        assert_eq!(card.repetitions, 3);
        assert_eq!(card.interval, 7);
        assert_eq!(card.status, MasteryStatus::Review);

        // Rep 4: Easy -> interval >= 14, Mastered
        StorageEngine::apply_sm2_review(&mut card, ReviewGrade::Easy);
        assert_eq!(card.repetitions, 4);
        assert!(card.interval >= 14);
        assert_eq!(card.status, MasteryStatus::Mastered);

        // Reset on Again -> repetitions 0, interval 0, Learning
        StorageEngine::apply_sm2_review(&mut card, ReviewGrade::Again);
        assert_eq!(card.repetitions, 0);
        assert_eq!(card.interval, 0);
        assert_eq!(card.status, MasteryStatus::Learning);
        assert!(card.ease_factor >= 1.3);

        // Hard -> repetitions 0, interval 1, Learning
        StorageEngine::apply_sm2_review(&mut card, ReviewGrade::Hard);
        assert_eq!(card.repetitions, 0);
        assert_eq!(card.interval, 1);
        assert_eq!(card.status, MasteryStatus::Learning);
        assert!(card.ease_factor >= 1.3);
    }

    #[test]
    fn v020_legacy_state_json_deserializes_with_full_backward_compatibility() {
        let legacy_json = r#"{
            "decks": [
                {"id": "cet6-core", "name": "CET-6", "subtitle": "sub", "icon": "🎓", "category": "vocab"}
            ],
            "cards": [
                {
                    "id": "cet6-1",
                    "deck_id": "cet6-core",
                    "group_name": "第1组",
                    "kind": "vocab",
                    "front": "vulnerable",
                    "back": "脆弱的",
                    "pos": "adj.",
                    "phonetic": null,
                    "note": null,
                    "tags": ["CET6"],
                    "starred": true,
                    "status": "review",
                    "interval": 3,
                    "ease_factor": 2.5,
                    "repetitions": 2,
                    "next_review": "2026-12-20"
                }
            ],
            "quick_jots": [],
            "daily_reviewed_count": 5,
            "streak_days": 2,
            "last_study_date": "2026-12-17",
            "obsidian_vault_path": null
        }"#;

        let state: AppStateData =
            serde_json::from_str(legacy_json).expect("v0.2.0 JSON must deserialize seamlessly");
        assert_eq!(state.scheduler, SchedulerKind::Sm2);
        assert!(state.review_logs.is_empty());
        assert_eq!(state.cards.len(), 1);
        let c = &state.cards[0];
        assert_eq!(c.stability, 0.0);
        assert_eq!(c.difficulty, 0.0);
        assert_eq!(c.retrievability, 1.0);
        assert_eq!(c.interval, 3);
    }

    #[test]
    fn default_initial_state_works_cleanly_without_vault_path() {
        let _lock = TEST_ENV_LOCK.lock().unwrap();
        let prev = std::env::var(VAULT_DIR_ENV_VAR).ok();
        std::env::remove_var(VAULT_DIR_ENV_VAR);

        let state = StorageEngine::default_initial_state();

        if let Some(v) = prev {
            std::env::set_var(VAULT_DIR_ENV_VAR, v);
        }

        assert_eq!(state.obsidian_vault_path, None);
        assert_eq!(state.scheduler, SchedulerKind::Fsrs);
        assert_eq!(state.decks.len(), 4);
        assert!(!state.cards.is_empty());
        assert!(state.cards.iter().any(|c| c.id == "tech-1"));
        assert!(!state.quick_jots.is_empty());
    }

    #[test]
    fn unified_review_switches_between_fsrs_and_sm2_and_logs_reviews() {
        let mut state = StorageEngine::default_initial_state();
        let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();

        // FSRS mode
        state.scheduler = SchedulerKind::Fsrs;
        assert!(StorageEngine::apply_review_with_scheduler(&mut state, "tech-1", ReviewGrade::Good, today));
        assert_eq!(state.review_logs.len(), 1);
        assert_eq!(state.review_logs[0].scheduler, SchedulerKind::Fsrs);
        let card = state.cards.iter().find(|c| c.id == "tech-1").unwrap();
        assert!(card.stability > 0.0);
        assert!(card.difficulty >= 1.0);

        // Switch to SM-2 and review next day
        state.scheduler = SchedulerKind::Sm2;
        let next_day = today + Duration::days(1);
        assert!(StorageEngine::apply_review_with_scheduler(&mut state, "tech-1", ReviewGrade::Easy, next_day));
        assert_eq!(state.review_logs.len(), 2);
        assert_eq!(state.review_logs[1].scheduler, SchedulerKind::Sm2);
        assert_eq!(state.streak_days, 2);
        assert_eq!(state.daily_reviewed_count, 1);
    }
}
