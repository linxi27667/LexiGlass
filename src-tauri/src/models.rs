use serde::{Deserialize, Serialize};

/// 记忆卡片类型：既支持背单词，也支持记代码片段、记知识问答、记通用笔记
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CardKind {
    Vocab,   // 英语单词 / 短语
    Snippet, // 代码片段 / Linux命令 / C语言语法
    Note,    // 知识问答 / 概念卡片 / 其它记忆项
}

impl Default for CardKind {
    fn default() -> Self {
        Self::Vocab
    }
}

/// 记忆掌握状态
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MasteryStatus {
    New,      // 未学习
    Learning, // 学习中 / 模糊
    Review,   // 待复习
    Mastered, // 已掌握
}

impl Default for MasteryStatus {
    fn default() -> Self {
        Self::New
    }
}

/// 间隔重复调度算法选择（支持 SM-2 经典算法与 FSRS v4.5/v5 现代算法无缝切换）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SchedulerKind {
    Fsrs,
    Sm2,
}

impl Default for SchedulerKind {
    fn default() -> Self {
        // 兼容 v0.2.0 历史持久化 JSON（缺省 scheduler 字段时默认为 SM-2，新初始化状态使用 FSRS）
        Self::Sm2
    }
}

fn default_ease_factor() -> f32 {
    2.5
}

fn default_retrievability() -> f64 {
    1.0
}

/// 核心记忆卡片结构（完全兼容 v0.2.0 旧版卡片 JSON，新增 FSRS 字段均带 serde default）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryCard {
    pub id: String,
    pub deck_id: String,
    #[serde(default)]
    pub group_name: String,       // 例如 "第1组" 或分类子组
    #[serde(default)]
    pub kind: CardKind,
    pub front: String,            // 正面：单词 / 问题 / 命令
    pub back: String,             // 背面：中文释义 / 答案详解
    #[serde(default)]
    pub pos: Option<String>,      // 词性 (如 adj. / v. / n.) 或副标题
    #[serde(default)]
    pub phonetic: Option<String>, // 音标或简短提示
    #[serde(default)]
    pub note: Option<String>,     // 补充笔记 / 例句 / 代码块 / 熟词僻义
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub starred: bool,            // ★ 重点标记
    #[serde(default)]
    pub status: MasteryStatus,
    #[serde(default)]
    pub interval: u32,            // 复习间隔（天）
    #[serde(default = "default_ease_factor")]
    pub ease_factor: f32,         // SM-2 难度系数（默认 2.5）
    #[serde(default)]
    pub repetitions: u32,         // 连续记对次数
    #[serde(default)]
    pub next_review: Option<String>,
    // ===== FSRS v4.5 / v5 记忆状态字段（向后兼容旧版 JSON） =====
    #[serde(default)]
    pub stability: f64,           // 记忆稳定性 S（天，R 降至 90% 的时间）
    #[serde(default)]
    pub difficulty: f64,          // 记忆难度 D（范围 1.0 ~ 10.0）
    #[serde(default)]
    pub elapsed_days: u32,        // 距离上次复习已过去的天数
    #[serde(default)]
    pub scheduled_days: u32,      // 本次算法规划的间隔天数
    #[serde(default = "default_retrievability")]
    pub retrievability: f64,      // 当前预测可提取概率 R（0.0 ~ 1.0）
    #[serde(default)]
    pub lapses: u32,              // 遗忘次数（评 Again 的次数）
    #[serde(default)]
    pub last_review: Option<String>, // 上次复习日期 YYYY-MM-DD
}

/// 卡组（Deck）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Deck {
    pub id: String,
    pub name: String,
    pub subtitle: String,
    pub icon: String,
    pub category: String, // "vocab" | "tech" | "custom"
}

/// 大屏角落「随手记」气泡条目 (Quick-Jot Item)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickJotItem {
    pub id: String,
    pub content: String,        // 随手记正文（单词、灵感、命令或待办）
    pub translation: String,    // 释义或补充说明（如果是生词可自动匹配）
    pub pos: String,            // 词性或类型标签（如 "v." / "随手记" / "Linux"）
    pub tag: String,            // "#六级生词" | "#灵感" | "#代码" | "#待办"
    pub created_at: String,     // 记录时间
    pub pinned: bool,           // 是否在角落气泡轮播中置顶
    pub promoted_to_deck: bool, // 是否已转入正式记忆卡组
}

/// 复习评分档位
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ReviewGrade {
    Again = 1, // 忘了（重置/遗忘）
    Hard = 2,  // 模糊（困难）
    Good = 3,  // 认识（正常推进）
    Easy = 4,  // 秒答（极易掌握）
}

impl ReviewGrade {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Again,
            2 => Self::Hard,
            3 => Self::Good,
            _ => Self::Easy,
        }
    }
}

/// 每日复习流水记录（驱动 365 天热力图、连续打卡与记忆保持率分析）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewLogEntry {
    pub date: String, // YYYY-MM-DD
    pub card_id: String,
    pub deck_id: String,
    pub grade: u8, // 1..=4
    #[serde(default)]
    pub scheduler: SchedulerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicted_retrievability: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_days: Option<u32>,
}

/// 预测四个评分档位对应的下次复习天数（供前端按钮实时提示）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IntervalPreview {
    pub scheduler: SchedulerKind,
    pub again_days: u32,
    pub hard_days: u32,
    pub good_days: u32,
    pub easy_days: u32,
}

/// 全局应用持久化状态（完全兼容 v0.2.0 lexiglass_state.json）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppStateData {
    pub decks: Vec<Deck>,
    pub cards: Vec<MemoryCard>,
    pub quick_jots: Vec<QuickJotItem>,
    pub daily_reviewed_count: u32,
    pub streak_days: u32,
    pub last_study_date: String,
    pub obsidian_vault_path: Option<String>,
    #[serde(default)]
    pub scheduler: SchedulerKind,
    #[serde(default)]
    pub review_logs: Vec<ReviewLogEntry>,
}
