//! 卡组导入 / 导出引擎（JSON 完整备份 · RFC 4180 CSV · Anki TSV）
//!
//! 全部格式支持特殊字符转义（引号、逗号、换行、制表符）与基于 `(deck_id, front.to_lowercase())`
//! 的自动去重或覆盖合并。

use crate::models::{AppStateData, CardKind, MasteryStatus, MemoryCard};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeckBackupEnvelope {
    pub schema_version: String,
    pub deck_id: Option<String>,
    pub cards: Vec<MemoryCard>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportReport {
    pub format: String,
    pub imported: usize,
    pub updated: usize,
    pub skipped_duplicates: usize,
    pub total_cards_after: usize,
}

fn filter_cards<'a>(cards: &'a [MemoryCard], deck_id: Option<&str>) -> Vec<&'a MemoryCard> {
    match deck_id {
        Some(id) if !id.trim().is_empty() && id != "all" => {
            cards.iter().filter(|c| c.deck_id == id).collect()
        }
        _ => cards.iter().collect(),
    }
}

fn normalize_key(deck_id: &str, front: &str) -> (String, String) {
    (deck_id.trim().to_string(), front.trim().to_lowercase())
}

fn default_card(deck_id: &str, front: String, back: String) -> MemoryCard {
    MemoryCard {
        id: format!("imp-{}", Uuid::new_v4()),
        deck_id: deck_id.to_string(),
        group_name: "导入词卡".into(),
        kind: CardKind::Vocab,
        front,
        back,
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

fn merge_imported_cards(
    state: &mut AppStateData,
    incoming: Vec<MemoryCard>,
    format: &str,
    overwrite_duplicates: bool,
) -> ImportReport {
    let mut index_map: HashMap<(String, String), usize> = HashMap::new();
    for (idx, card) in state.cards.iter().enumerate() {
        index_map.insert(normalize_key(&card.deck_id, &card.front), idx);
    }

    let mut imported = 0usize;
    let mut updated = 0usize;
    let mut skipped_duplicates = 0usize;

    for mut card in incoming {
        card.front = card.front.trim().to_string();
        card.back = card.back.trim().to_string();
        if card.front.is_empty() || card.back.is_empty() {
            continue;
        }
        let key = normalize_key(&card.deck_id, &card.front);
        if let Some(&existing_idx) = index_map.get(&key) {
            if overwrite_duplicates {
                // 保留原卡片 ID 与学习进度，更新内容字段
                let existing = &mut state.cards[existing_idx];
                existing.back = card.back;
                if card.pos.is_some() {
                    existing.pos = card.pos;
                }
                if card.phonetic.is_some() {
                    existing.phonetic = card.phonetic;
                }
                if card.note.is_some() {
                    existing.note = card.note;
                }
                if !card.tags.is_empty() {
                    existing.tags = card.tags;
                }
                existing.starred = existing.starred || card.starred;
                updated += 1;
            } else {
                skipped_duplicates += 1;
            }
        } else {
            let new_idx = state.cards.len();
            if card.id.trim().is_empty() {
                card.id = format!("imp-{}", Uuid::new_v4());
            }
            state.cards.push(card);
            index_map.insert(key, new_idx);
            imported += 1;
        }
    }

    ImportReport {
        format: format.to_string(),
        imported,
        updated,
        skipped_duplicates,
        total_cards_after: state.cards.len(),
    }
}

// ==================== JSON 备份导出 / 导入 ====================

pub fn export_deck_json(state: &AppStateData, deck_id: Option<&str>) -> Result<String, String> {
    let cards: Vec<MemoryCard> = filter_cards(&state.cards, deck_id)
        .into_iter()
        .cloned()
        .collect();
    let envelope = DeckBackupEnvelope {
        schema_version: "lexiglass-backup-v3".into(),
        deck_id: deck_id.map(|s| s.to_string()),
        cards,
    };
    serde_json::to_string_pretty(&envelope).map_err(|e| format!("JSON 导出失败: {}", e))
}

pub fn import_deck_json(
    state: &mut AppStateData,
    default_deck_id: &str,
    payload: &str,
    overwrite_duplicates: bool,
) -> Result<ImportReport, String> {
    let trimmed = payload.trim().trim_start_matches('\u{feff}');
    let mut cards: Vec<MemoryCard> = if let Ok(env) = serde_json::from_str::<DeckBackupEnvelope>(trimmed) {
        env.cards
    } else if let Ok(raw_list) = serde_json::from_str::<Vec<MemoryCard>>(trimmed) {
        raw_list
    } else if let Ok(full_state) = serde_json::from_str::<AppStateData>(trimmed) {
        full_state.cards
    } else {
        return Err("JSON 格式无法识别，请提供 LexiGlass 导出的 JSON 备份或卡片数组".into());
    };

    for card in &mut cards {
        if card.deck_id.trim().is_empty() {
            card.deck_id = default_deck_id.to_string();
        }
    }
    Ok(merge_imported_cards(state, cards, "json", overwrite_duplicates))
}

// ==================== RFC 4180 CSV 导出 / 导入 ====================

fn escape_csv_field(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

fn parse_csv_rows(input: &str) -> Vec<Vec<String>> {
    let cleaned = input.trim_start_matches('\u{feff}');
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_field = String::new();
    let mut in_quotes = false;
    let mut chars = cleaned.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current_field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current_field.push(ch);
            }
        } else {
            match ch {
                '"' if current_field.is_empty() => {
                    in_quotes = true;
                }
                ',' => {
                    current_row.push(std::mem::take(&mut current_field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    current_row.push(std::mem::take(&mut current_field));
                    if current_row.iter().any(|c| !c.trim().is_empty()) {
                        rows.push(std::mem::take(&mut current_row));
                    } else {
                        current_row.clear();
                    }
                }
                '\n' => {
                    current_row.push(std::mem::take(&mut current_field));
                    if current_row.iter().any(|c| !c.trim().is_empty()) {
                        rows.push(std::mem::take(&mut current_row));
                    } else {
                        current_row.clear();
                    }
                }
                _ => current_field.push(ch),
            }
        }
    }

    if !current_field.is_empty() || !current_row.is_empty() {
        current_row.push(current_field);
        if current_row.iter().any(|c| !c.trim().is_empty()) {
            rows.push(current_row);
        }
    }

    rows
}

pub fn export_deck_csv(state: &AppStateData, deck_id: Option<&str>) -> String {
    let cards = filter_cards(&state.cards, deck_id);
    let mut out = String::from("deck_id,group_name,kind,front,back,pos,phonetic,note,tags,starred\n");

    for c in cards {
        let kind_str = match c.kind {
            CardKind::Vocab => "vocab",
            CardKind::Snippet => "snippet",
            CardKind::Note => "note",
        };
        let tags_joined = c.tags.join(";");
        let fields = [
            c.deck_id.as_str(),
            c.group_name.as_str(),
            kind_str,
            c.front.as_str(),
            c.back.as_str(),
            c.pos.as_deref().unwrap_or(""),
            c.phonetic.as_deref().unwrap_or(""),
            c.note.as_deref().unwrap_or(""),
            tags_joined.as_str(),
            if c.starred { "true" } else { "false" },
        ];
        let line: Vec<String> = fields.iter().map(|f| escape_csv_field(f)).collect();
        out.push_str(&line.join(","));
        out.push('\n');
    }
    out
}

pub fn import_deck_csv(
    state: &mut AppStateData,
    default_deck_id: &str,
    payload: &str,
    overwrite_duplicates: bool,
) -> Result<ImportReport, String> {
    let rows = parse_csv_rows(payload);
    if rows.is_empty() {
        return Err("CSV 内容为空".into());
    }

    let first_lower: Vec<String> = rows[0].iter().map(|s| s.trim().to_lowercase()).collect();
    let has_header = first_lower.contains(&"front".to_string())
        || first_lower.contains(&"back".to_string())
        || first_lower.contains(&"word".to_string());

    let col_idx = |name: &str| -> Option<usize> {
        first_lower.iter().position(|h| h == name)
    };

    let mut incoming: Vec<MemoryCard> = Vec::new();
    let data_rows = if has_header { &rows[1..] } else { &rows[..] };

    for row in data_rows {
        let get = |idx: Option<usize>| -> String {
            idx.and_then(|i| row.get(i))
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        };

        let (deck_id, group_name, kind_str, front, back, pos, phonetic, note, tags_raw, starred_raw) =
            if has_header {
                (
                    get(col_idx("deck_id")),
                    get(col_idx("group_name")),
                    get(col_idx("kind")),
                    get(col_idx("front").or_else(|| col_idx("word"))),
                    get(col_idx("back").or_else(|| col_idx("meaning"))),
                    get(col_idx("pos")),
                    get(col_idx("phonetic")),
                    get(col_idx("note")),
                    get(col_idx("tags")),
                    get(col_idx("starred")),
                )
            } else {
                // 简洁无表头格式：front,back[,pos[,note]]
                (
                    String::new(),
                    String::new(),
                    String::new(),
                    get(Some(0)),
                    get(Some(1)),
                    get(Some(2)),
                    String::new(),
                    get(Some(3)),
                    String::new(),
                    String::new(),
                )
            };

        if front.is_empty() || back.is_empty() {
            continue;
        }
        let target_deck = if deck_id.is_empty() {
            default_deck_id
        } else {
            &deck_id
        };
        let mut card = default_card(target_deck, front, back);
        if !group_name.is_empty() {
            card.group_name = group_name;
        }
        card.kind = match kind_str.to_lowercase().as_str() {
            "snippet" => CardKind::Snippet,
            "note" => CardKind::Note,
            _ => CardKind::Vocab,
        };
        if !pos.is_empty() {
            card.pos = Some(pos);
        }
        if !phonetic.is_empty() {
            card.phonetic = Some(phonetic);
        }
        if !note.is_empty() {
            card.note = Some(note);
        }
        if !tags_raw.is_empty() {
            card.tags = tags_raw
                .split([';', ' '])
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect();
        }
        card.starred = matches!(starred_raw.to_lowercase().as_str(), "true" | "1" | "yes" | "★");
        incoming.push(card);
    }

    Ok(merge_imported_cards(state, incoming, "csv", overwrite_duplicates))
}

// ==================== Anki TSV 导出 / 导入 ====================

fn escape_anki_tsv_cell(text: &str) -> String {
    text.replace('\t', "    ")
        .replace("\r\n", "<br>")
        .replace('\n', "<br>")
        .replace('\r', "<br>")
}

fn unescape_anki_tsv_cell(text: &str) -> String {
    text.replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
}

pub fn export_deck_anki_tsv(state: &AppStateData, deck_id: Option<&str>) -> String {
    let cards = filter_cards(&state.cards, deck_id);
    let mut out = String::from("#separator:tab\n#html:true\n#columns:Front\tBack\tTags\n");
    for c in cards {
        let front = escape_anki_tsv_cell(&c.front);
        let mut back_full = c.back.clone();
        if let Some(ref pos) = c.pos {
            if !pos.trim().is_empty() {
                back_full = format!("[{}] {}", pos.trim(), back_full);
            }
        }
        if let Some(ref note) = c.note {
            if !note.trim().is_empty() {
                back_full.push('\n');
                back_full.push_str(note.trim());
            }
        }
        let back = escape_anki_tsv_cell(&back_full);
        let mut tags: Vec<String> = c
            .tags
            .iter()
            .map(|t| t.replace(' ', "_"))
            .filter(|t| !t.is_empty())
            .collect();
        if c.starred && !tags.iter().any(|t| t == "starred") {
            tags.push("starred".into());
        }
        out.push_str(&format!("{}\t{}\t{}\n", front, back, tags.join(" ")));
    }
    out
}

pub fn import_deck_anki_tsv(
    state: &mut AppStateData,
    default_deck_id: &str,
    payload: &str,
    overwrite_duplicates: bool,
) -> Result<ImportReport, String> {
    let cleaned = payload.trim_start_matches('\u{feff}');
    let mut incoming: Vec<MemoryCard> = Vec::new();

    for raw_line in cleaned.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 2 {
            continue;
        }
        let front = unescape_anki_tsv_cell(parts[0]).trim().to_string();
        let back = unescape_anki_tsv_cell(parts[1]).trim().to_string();
        if front.is_empty() || back.is_empty() {
            continue;
        }
        let mut card = default_card(default_deck_id, front, back);
        card.group_name = "Anki导入".into();

        if let Some(raw_tags) = parts.get(2) {
            let tags: Vec<String> = raw_tags
                .split_whitespace()
                .map(|s| s.to_string())
                .collect();
            if tags.iter().any(|t| t.eq_ignore_ascii_case("starred")) {
                card.starred = true;
            }
            card.tags = tags;
        }
        incoming.push(card);
    }

    if incoming.is_empty() {
        return Err("未在 Anki TSV 内容中解析到有效卡片（每行需以 Tab 分隔正面与背面）".into());
    }

    Ok(merge_imported_cards(state, incoming, "anki_tsv", overwrite_duplicates))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::StorageEngine;

    #[test]
    fn csv_round_trip_handles_commas_quotes_newlines_and_deduplication() {
        let mut state = StorageEngine::default_initial_state();
        state.cards.push(MemoryCard {
            id: "csv-special-1".into(),
            deck_id: "tech-notes".into(),
            group_name: "特殊字符组".into(),
            kind: CardKind::Snippet,
            front: "printf(\"hello, world\")".into(),
            back: "输出 \"hello, world\"\n第二行说明".into(),
            pos: Some("C语言".into()),
            phonetic: None,
            note: Some("含逗号, 与 \"双引号\"".into()),
            tags: vec!["C".into(), "IO".into()],
            starred: true,
            status: MasteryStatus::Review,
            interval: 5,
            ease_factor: 2.5,
            repetitions: 2,
            next_review: None,
            stability: 5.0,
            difficulty: 4.5,
            elapsed_days: 1,
            scheduled_days: 5,
            retrievability: 0.95,
            lapses: 0,
            last_review: None,
        });

        let csv_text = export_deck_csv(&state, Some("tech-notes"));
        assert!(csv_text.contains("\"printf(\"\"hello, world\"\")\""));

        // 导入到一个空卡片列表的状态中 -> 全部导入成功
        let mut fresh = StorageEngine::default_initial_state();
        fresh.cards.clear();
        let rep1 = import_deck_csv(&mut fresh, "tech-notes", &csv_text, false).unwrap();
        assert_eq!(rep1.imported, 2); // tech-1 + csv-special-1
        assert_eq!(rep1.skipped_duplicates, 0);

        let restored = fresh
            .cards
            .iter()
            .find(|c| c.front == "printf(\"hello, world\")")
            .expect("restored special card");
        assert_eq!(restored.back, "输出 \"hello, world\"\n第二行说明");
        assert_eq!(restored.note.as_deref(), Some("含逗号, 与 \"双引号\""));
        assert!(restored.starred);

        // 再次导入相同 CSV，不开启覆盖 -> 全部跳过重复
        let rep2 = import_deck_csv(&mut fresh, "tech-notes", &csv_text, false).unwrap();
        assert_eq!(rep2.imported, 0);
        assert_eq!(rep2.skipped_duplicates, 2);

        // 开启覆盖 -> updated == 2
        let rep3 = import_deck_csv(&mut fresh, "tech-notes", &csv_text, true).unwrap();
        assert_eq!(rep3.updated, 2);
    }

    #[test]
    fn anki_tsv_and_json_backup_round_trip() {
        let state = StorageEngine::default_initial_state();
        let tsv = export_deck_anki_tsv(&state, Some("tech-notes"));
        assert!(tsv.starts_with("#separator:tab"));

        let mut target = StorageEngine::default_initial_state();
        target.cards.clear();
        let tsv_rep = import_deck_anki_tsv(&mut target, "tech-notes", &tsv, false).unwrap();
        assert_eq!(tsv_rep.imported, 1);
        assert!(target.cards[0].front.contains("Linux"));

        // JSON 完整备份往返
        let json_str = export_deck_json(&state, None).unwrap();
        let mut target2 = StorageEngine::default_initial_state();
        target2.cards.clear();
        let json_rep = import_deck_json(&mut target2, "cet6-core", &json_str, false).unwrap();
        assert_eq!(json_rep.imported, state.cards.len());
    }

    #[test]
    fn anki_tsv_unescapes_br_and_ignores_comments_with_dedup() {
        let mut state = StorageEngine::default_initial_state();
        state.cards.clear();
        let payload = "\
#separator:tab\n\
#html:true\n\
ephemeral\t短暂的<br>例句: ephemeral beauty\tCET6 starred\n\
EPHEMERAL\t重复大小写词条\tCET6\n";
        let rep = import_deck_anki_tsv(&mut state, "cet6-core", payload, false).unwrap();
        assert_eq!(rep.imported, 1);
        assert_eq!(rep.skipped_duplicates, 1);
        assert_eq!(state.cards[0].back, "短暂的\n例句: ephemeral beauty");
        assert!(state.cards[0].starred);
    }
}
