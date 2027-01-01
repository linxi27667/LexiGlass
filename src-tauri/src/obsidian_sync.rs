use crate::models::{AppStateData, CardKind, MasteryStatus, MemoryCard, QuickJotItem};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

pub const VAULT_DIR_ENV_VAR: &str = "LEXIGLASS_VAULT_DIR";

/// 按优先级解析 Obsidian 词库目录：
/// 1. 显式传入的 `explicit` 参数
/// 2. 已持久化的 `persisted` 路径
/// 3. 环境变量 `LEXIGLASS_VAULT_DIR`（非空时）
/// 4. 均未配置则返回 `None`
pub fn resolve_vault_dir_with_env(
    explicit: Option<&str>,
    persisted: Option<&str>,
    env_val: Option<&str>,
) -> Option<String> {
    for candidate in [explicit, persisted, env_val] {
        if let Some(raw) = candidate {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn resolve_vault_dir(explicit: Option<&str>, persisted: Option<&str>) -> Option<String> {
    let env_val = std::env::var(VAULT_DIR_ENV_VAR).ok();
    resolve_vault_dir_with_env(explicit, persisted, env_val.as_deref())
}

/// 校验并持久化用户的 Obsidian 词库目录路径
pub fn set_vault_path_in_state(data: &mut AppStateData, vault_dir: &str) -> Result<String, String> {
    let trimmed = vault_dir.trim();
    if trimmed.is_empty() {
        return Err("Obsidian 词库目录路径不能为空".into());
    }
    let dir_path = Path::new(trimmed);
    if !dir_path.exists() || !dir_path.is_dir() {
        return Err(format!("Obsidian 词库目录不存在或不是有效文件夹: {}", trimmed));
    }
    let normalized = trimmed.to_string();
    data.obsidian_vault_path = Some(normalized.clone());
    Ok(normalized)
}

/// 同步指定或已配置 Obsidian 目录中的《六级单词.md》和《四级单词.md》到状态中
pub fn sync_vault_into_state(
    data: &mut AppStateData,
    explicit_vault_dir: Option<&str>,
) -> Result<(usize, usize), String> {
    let dir_str = resolve_vault_dir(explicit_vault_dir, data.obsidian_vault_path.as_deref())
        .ok_or_else(|| {
            "尚未配置 Obsidian 词库目录，请先在设置中指定包含《六级单词.md》或《四级单词.md》的文件夹，或设置环境变量 LEXIGLASS_VAULT_DIR"
                .to_string()
        })?;

    let dir_path = Path::new(&dir_str);
    if !dir_path.exists() || !dir_path.is_dir() {
        return Err(format!("Obsidian 词库目录不存在或无法访问: {}", dir_str));
    }

    let cet6_path = dir_path.join("六级单词.md");
    let cet4_path = dir_path.join("四级单词.md");

    let parsed_cet6 = if cet6_path.exists() {
        Some(parse_obsidian_vocab_markdown(&cet6_path, "cet6-core", "CET6")?)
    } else {
        None
    };
    let parsed_cet4 = if cet4_path.exists() {
        Some(parse_obsidian_vocab_markdown(&cet4_path, "cet4-core", "CET4")?)
    } else {
        None
    };

    if parsed_cet6.is_none() && parsed_cet4.is_none() {
        return Err(format!(
            "目录 {} 中未找到《六级单词.md》或《四级单词.md》",
            dir_str
        ));
    }

    let mut cet6_count = 0usize;
    let mut cet4_count = 0usize;

    if let Some(fresh_cet6) = parsed_cet6 {
        cet6_count = fresh_cet6.len();
        data.cards.retain(|c| c.deck_id != "cet6-core");
        data.cards.extend(fresh_cet6);
    }
    if let Some(fresh_cet4) = parsed_cet4 {
        cet4_count = fresh_cet4.len();
        data.cards.retain(|c| c.deck_id != "cet4-core");
        data.cards.extend(fresh_cet4);
    }

    data.obsidian_vault_path = Some(dir_str);
    Ok((cet6_count, cet4_count))
}

/// 从本地 Obsidian 知识库的 `六级单词.md` 或 `四级单词.md` 解析 Markdown 表格词汇
pub fn parse_obsidian_vocab_markdown(
    file_path: &Path,
    deck_id: &str,
    default_tag: &str,
) -> Result<Vec<MemoryCard>, String> {
    let content = fs::read_to_string(file_path)
        .map_err(|e| format!("读取 Markdown 词库失败 ({}): {}", file_path.display(), e))?;

    let mut cards = Vec::new();
    let mut current_group = String::from("第1组");
    let mut in_vocab_groups = false;
    let mut index = 0usize;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.starts_with("## 第") && line.contains("组") {
            current_group = line.trim_start_matches('#').trim().to_string();
            in_vocab_groups = true;
            continue;
        }
        if line.starts_with("# 一、") || line.starts_with("### 📋") {
            break;
        }
        if !in_vocab_groups || !line.starts_with('|') {
            continue;
        }

        let cols: Vec<&str> = line
            .trim_matches('|')
            .split('|')
            .map(|c| c.trim())
            .collect();
        if cols.len() < 3 {
            continue;
        }
        let raw_word = cols[0];
        let meaning = cols[1];
        let pos = cols[2];

        if raw_word == "单词/短语" || raw_word.starts_with(':') || raw_word.starts_with('-') {
            continue;
        }

        let starred = raw_word.contains('★');
        let clean_word = raw_word.replace('★', "").trim().to_string();
        if clean_word.is_empty() {
            continue;
        }

        index += 1;
        cards.push(MemoryCard {
            id: format!("{}-{}", deck_id, index),
            deck_id: deck_id.to_string(),
            group_name: current_group.clone(),
            kind: CardKind::Vocab,
            front: clean_word,
            back: meaning.to_string(),
            pos: Some(pos.to_string()),
            phonetic: None,
            note: None,
            tags: vec![default_tag.to_string(), current_group.clone()],
            starred,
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
    }

    Ok(cards)
}

/// 将大屏角落「随手记」条目同步追加到 Obsidian Markdown 随手记/词库文档
pub fn append_quick_jot_to_markdown(file_path: &Path, item: &QuickJotItem) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_path)
        .map_err(|e| format!("打开 Markdown 文件失败: {}", e))?;

    let row = format!(
        "\n| {} | {} | {} | {} | {} |",
        item.content, item.translation, item.pos, item.tag, item.created_at
    );
    file.write_all(row.as_bytes())
        .map_err(|e| format!("写入随手记到 Markdown 失败: {}", e))
}

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::StorageEngine;
    use std::path::PathBuf;
    use uuid::Uuid;

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{}-{}", prefix, Uuid::new_v4()));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct EnvGuard(Option<String>);
    impl EnvGuard {
        fn set(val: Option<&str>) -> Self {
            let prev = std::env::var(VAULT_DIR_ENV_VAR).ok();
            match val {
                Some(v) => std::env::set_var(VAULT_DIR_ENV_VAR, v),
                None => std::env::remove_var(VAULT_DIR_ENV_VAR),
            }
            Self(prev)
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(prev) => std::env::set_var(VAULT_DIR_ENV_VAR, prev),
                None => std::env::remove_var(VAULT_DIR_ENV_VAR),
            }
        }
    }

    #[test]
    fn parse_obsidian_vocab_markdown_parses_groups_stars_and_stops() {
        let tmp = TempDirGuard::new("lexiglass-parse");
        let md_path = tmp.0.join("六级单词.md");
        let sample = "\
# 标题\n\
\n\
## 第1组 核心词汇\n\
| 单词/短语 | 释义 | 词性 |\n\
| :--- | :--- | :--- |\n\
| vulnerable ★ | 易受伤的；脆弱的 | adj. |\n\
| ambiguous | 模棱两可的 | adj. |\n\
\n\
## 第2组 进阶词汇\n\
| 单词/短语 | 释义 | 词性 |\n\
| --- | --- | --- |\n\
| ★ mitigate | 减轻；缓和 | v. |\n\
\n\
### 📋 附录\n\
| ignored | 不应再解析 | n. |\n";
        fs::write(&md_path, sample).expect("write markdown");

        let cards = parse_obsidian_vocab_markdown(&md_path, "cet6-core", "CET6")
            .expect("parse markdown");
        assert_eq!(cards.len(), 3);

        assert_eq!(cards[0].id, "cet6-core-1");
        assert_eq!(cards[0].front, "vulnerable");
        assert_eq!(cards[0].back, "易受伤的；脆弱的");
        assert_eq!(cards[0].pos.as_deref(), Some("adj."));
        assert_eq!(cards[0].group_name, "第1组 核心词汇");
        assert!(cards[0].starred);

        assert_eq!(cards[1].front, "ambiguous");
        assert!(!cards[1].starred);

        assert_eq!(cards[2].front, "mitigate");
        assert_eq!(cards[2].group_name, "第2组 进阶词汇");
        assert!(cards[2].starred);
    }

    #[test]
    fn append_quick_jot_to_markdown_creates_and_appends_row() {
        let tmp = TempDirGuard::new("lexiglass-jot");
        let md_path = tmp.0.join("随手记.md");
        fs::write(&md_path, "| 词条 | 释义 | 词性 | 标签 | 时间 |\n| --- | --- | --- | --- | --- |")
            .expect("seed file");

        let item = QuickJotItem {
            id: "jot-test-1".into(),
            content: "resilience".into(),
            translation: "n. 韧性；恢复力".into(),
            pos: "n.".into(),
            tag: "#六级生词".into(),
            created_at: "2026-12-18 10:00".into(),
            pinned: true,
            promoted_to_deck: false,
        };

        append_quick_jot_to_markdown(&md_path, &item).expect("append jot");
        let content = fs::read_to_string(&md_path).expect("read appended file");
        assert!(content.contains("| resilience | n. 韧性；恢复力 | n. | #六级生词 | 2026-12-18 10:00 |"));
    }

    #[test]
    fn resolve_vault_dir_respects_priority_order() {
        assert_eq!(
            resolve_vault_dir_with_env(Some("  /explicit  "), Some("/persisted"), Some("/env")).as_deref(),
            Some("/explicit")
        );
        assert_eq!(
            resolve_vault_dir_with_env(Some("   "), Some("/persisted"), Some("/env")).as_deref(),
            Some("/persisted")
        );
        assert_eq!(
            resolve_vault_dir_with_env(None, Some(""), Some("/env")).as_deref(),
            Some("/env")
        );
        assert_eq!(
            resolve_vault_dir_with_env(None, None, Some("  ")),
            None
        );
    }

    #[test]
    fn sync_vault_into_state_syncs_both_cet6_and_cet4_and_persists_path() {
        let _lock = TEST_ENV_LOCK.lock().unwrap();
        let _env = EnvGuard::set(None);
        let tmp = TempDirGuard::new("lexiglass-sync-both");

        let cet6_md = "## 第1组\n| 单词/短语 | 释义 | 词性 |\n| --- | --- | --- |\n| foster ★ | 促进 | v. |\n";
        let cet4_md = "## 第1组\n| 单词/短语 | 释义 | 词性 |\n| --- | --- | --- |\n| adapt | 适应 | v. |\n";
        fs::write(tmp.0.join("六级单词.md"), cet6_md).unwrap();
        fs::write(tmp.0.join("四级单词.md"), cet4_md).unwrap();

        let mut data = StorageEngine::default_initial_state();
        assert_eq!(data.obsidian_vault_path, None);

        // Unconfigured error returns localized message
        let err = sync_vault_into_state(&mut data, None).unwrap_err();
        assert!(err.contains("尚未配置 Obsidian 词库目录"));

        let dir_str = tmp.0.to_string_lossy().to_string();
        let (c6, c4) = sync_vault_into_state(&mut data, Some(&dir_str)).expect("sync both");
        assert_eq!(c6, 1);
        assert_eq!(c4, 1);
        assert_eq!(data.obsidian_vault_path.as_deref(), Some(dir_str.as_str()));
        assert!(data.cards.iter().any(|c| c.deck_id == "cet6-core" && c.front == "foster"));
        assert!(data.cards.iter().any(|c| c.deck_id == "cet4-core" && c.front == "adapt"));
        assert!(data.cards.iter().any(|c| c.deck_id == "tech-notes"));
    }

    #[test]
    fn sync_vault_into_state_uses_env_var_fallback() {
        let _lock = TEST_ENV_LOCK.lock().unwrap();
        let tmp = TempDirGuard::new("lexiglass-sync-env");
        let cet4_md = "## 第1组\n| 单词/短语 | 释义 | 词性 |\n| --- | --- | --- |\n| vivid | 生动的 | adj. |\n";
        fs::write(tmp.0.join("四级单词.md"), cet4_md).unwrap();

        let dir_str = tmp.0.to_string_lossy().to_string();
        let _env = EnvGuard::set(Some(&dir_str));

        let data = StorageEngine::default_initial_state();
        assert_eq!(data.obsidian_vault_path.as_deref(), Some(dir_str.as_str()));
        assert!(data.cards.iter().any(|c| c.deck_id == "cet4-core" && c.front == "vivid"));
    }

    #[test]
    fn set_vault_path_in_state_validates_and_persists_directory() {
        let tmp = TempDirGuard::new("lexiglass-set-path");
        let mut data = StorageEngine::default_initial_state();

        let empty_err = set_vault_path_in_state(&mut data, "   ").unwrap_err();
        assert!(empty_err.contains("不能为空"));

        let missing_dir = tmp.0.join("non-existent-dir");
        let missing_err =
            set_vault_path_in_state(&mut data, missing_dir.to_string_lossy().as_ref()).unwrap_err();
        assert!(missing_err.contains("不存在"));

        let dir_str = tmp.0.to_string_lossy().to_string();
        let saved = set_vault_path_in_state(&mut data, &format!("  {}  ", dir_str))
            .expect("valid dir should succeed");
        assert_eq!(saved, dir_str);
        assert_eq!(data.obsidian_vault_path.as_deref(), Some(dir_str.as_str()));
    }
}
