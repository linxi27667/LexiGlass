pub mod analytics;
pub mod calibration;
pub mod forecast;
pub mod fsrs;
pub mod io_deck;
pub mod models;
pub mod obsidian_sync;
pub mod storage;

use analytics::{compute_study_analytics_today, StudyAnalytics};
use calibration::{
    audit_deck_health, export_calibration_bins_tsv, export_health_issues_tsv,
    export_health_report_json, CalibrationConfig, DeckHealthReport, HealthAuditConfig,
};
use chrono::Local;
use forecast::{forecast_workload, ForecastConfig, ForecastMode, WorkloadForecastReport};
use io_deck::{
    export_deck_anki_tsv, export_deck_csv, export_deck_json, import_deck_anki_tsv,
    import_deck_csv, import_deck_json, ImportReport,
};
use models::{
    AppStateData, CardKind, IntervalPreview, MasteryStatus, MemoryCard, QuickJotItem, ReviewGrade,
    SchedulerKind,
};
use obsidian_sync::{set_vault_path_in_state, sync_vault_into_state};
use std::sync::Mutex;
use storage::StorageEngine;
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

pub struct AppState {
    pub engine: StorageEngine,
    pub data: Mutex<AppStateData>,
}

#[tauri::command]
fn get_app_state(state: State<'_, AppState>) -> AppStateData {
    state.data.lock().unwrap().clone()
}

#[tauri::command]
fn set_scheduler(
    state: State<'_, AppState>,
    scheduler: SchedulerKind,
) -> Result<AppStateData, String> {
    let mut data = state.data.lock().unwrap();
    data.scheduler = scheduler;
    state.engine.save(&data)?;
    Ok(data.clone())
}

#[tauri::command]
fn review_card(
    state: State<'_, AppState>,
    card_id: String,
    grade: u8,
) -> Result<AppStateData, String> {
    let mut data = state.data.lock().unwrap();
    let review_grade = ReviewGrade::from_u8(grade);
    let today = Local::now().date_naive();

    StorageEngine::apply_review_with_scheduler(&mut data, &card_id, review_grade, today);
    state.engine.save(&data)?;
    Ok(data.clone())
}

#[tauri::command]
fn preview_card_intervals(
    state: State<'_, AppState>,
    card_id: String,
) -> Result<IntervalPreview, String> {
    let data = state.data.lock().unwrap();
    let card = data
        .cards
        .iter()
        .find(|c| c.id == card_id)
        .ok_or_else(|| format!("未找到卡片: {}", card_id))?;
    Ok(StorageEngine::preview_intervals(
        card,
        data.scheduler,
        Local::now().date_naive(),
    ))
}

#[tauri::command]
fn get_study_analytics(state: State<'_, AppState>) -> StudyAnalytics {
    let data = state.data.lock().unwrap();
    compute_study_analytics_today(&data)
}

#[derive(Debug, Default, serde::Deserialize)]
struct WorkloadForecastRequest {
    horizon_days: Option<u32>,
    daily_new_cards: Option<usize>,
    target_retention: Option<f64>,
    daily_review_cap_warning: Option<usize>,
    monte_carlo_trials: Option<usize>,
    seed: Option<u64>,
    deck_id: Option<String>,
}

#[tauri::command]
fn get_workload_forecast(
    state: State<'_, AppState>,
    request: Option<WorkloadForecastRequest>,
) -> WorkloadForecastReport {
    let data = state.data.lock().unwrap();
    let req = request.unwrap_or_default();
    let mode = match req.monte_carlo_trials {
        Some(t) if t > 0 => ForecastMode::MonteCarlo {
            trials: t,
            seed: req.seed.unwrap_or(2026_0401),
        },
        _ => ForecastMode::Deterministic,
    };
    let mut cfg = ForecastConfig::days_30();
    cfg.horizon_days = req.horizon_days.unwrap_or(30).clamp(1, 365);
    cfg.daily_new_cards = req.daily_new_cards.unwrap_or(20);
    cfg.target_retention = req.target_retention.unwrap_or(0.90);
    cfg.daily_review_cap_warning = req.daily_review_cap_warning.unwrap_or(120);
    cfg.mode = mode;
    cfg.deck_id = req.deck_id;
    forecast_workload(&data.cards, Local::now().date_naive(), &cfg)
}

#[tauri::command]
fn get_deck_health_report(
    state: State<'_, AppState>,
    deck_id: Option<String>,
    num_bins: Option<usize>,
) -> DeckHealthReport {
    let data = state.data.lock().unwrap();
    let cal_cfg = CalibrationConfig {
        num_bins: num_bins.unwrap_or(10),
        deck_id: deck_id.clone(),
        ..CalibrationConfig::default()
    };
    let health_cfg = HealthAuditConfig {
        deck_id,
        ..HealthAuditConfig::default()
    };
    audit_deck_health(&data, Local::now().date_naive(), &cal_cfg, &health_cfg)
}

#[tauri::command]
fn export_deck_health_report(
    state: State<'_, AppState>,
    format: String,
    deck_id: Option<String>,
) -> Result<String, String> {
    let data = state.data.lock().unwrap();
    let cal_cfg = CalibrationConfig {
        deck_id: deck_id.clone(),
        ..CalibrationConfig::default()
    };
    let health_cfg = HealthAuditConfig {
        deck_id,
        ..HealthAuditConfig::default()
    };
    let report = audit_deck_health(&data, Local::now().date_naive(), &cal_cfg, &health_cfg);
    match format.trim().to_lowercase().as_str() {
        "json" => export_health_report_json(&report),
        "tsv" | "issues_tsv" => Ok(export_health_issues_tsv(&report)),
        "calibration_tsv" | "bins_tsv" => Ok(export_calibration_bins_tsv(&report.calibration)),
        other => Err(format!(
            "不支持的健康报告导出格式: {}（可选 json / issues_tsv / calibration_tsv）",
            other
        )),
    }
}

#[tauri::command]
fn export_cards(
    state: State<'_, AppState>,
    format: String,
    deck_id: Option<String>,
) -> Result<String, String> {
    let data = state.data.lock().unwrap();
    let target = deck_id.as_deref();
    match format.trim().to_lowercase().as_str() {
        "json" => export_deck_json(&data, target),
        "csv" => Ok(export_deck_csv(&data, target)),
        "anki" | "anki_tsv" | "tsv" => Ok(export_deck_anki_tsv(&data, target)),
        other => Err(format!("不支持的导出格式: {}（可选 json / csv / anki_tsv）", other)),
    }
}

#[tauri::command]
fn import_cards(
    state: State<'_, AppState>,
    format: String,
    deck_id: String,
    payload: String,
    overwrite_duplicates: Option<bool>,
) -> Result<ImportReport, String> {
    let mut data = state.data.lock().unwrap();
    let overwrite = overwrite_duplicates.unwrap_or(false);
    let report = match format.trim().to_lowercase().as_str() {
        "json" => import_deck_json(&mut data, &deck_id, &payload, overwrite)?,
        "csv" => import_deck_csv(&mut data, &deck_id, &payload, overwrite)?,
        "anki" | "anki_tsv" | "tsv" => import_deck_anki_tsv(&mut data, &deck_id, &payload, overwrite)?,
        other => {
            return Err(format!(
                "不支持的导入格式: {}（可选 json / csv / anki_tsv）",
                other
            ))
        }
    };
    state.engine.save(&data)?;
    Ok(report)
}

#[tauri::command]
fn toggle_star_card(
    state: State<'_, AppState>,
    card_id: String,
) -> Result<AppStateData, String> {
    let mut data = state.data.lock().unwrap();
    if let Some(card) = data.cards.iter_mut().find(|c| c.id == card_id) {
        card.starred = !card.starred;
    }
    state.engine.save(&data)?;
    Ok(data.clone())
}

/// 在大屏角落「随手记」气泡窗中极速添加一条单词或任意笔记
#[tauri::command]
fn add_quick_jot(
    state: State<'_, AppState>,
    content: String,
    translation: String,
    pos: String,
    tag: String,
    also_add_to_deck: bool,
) -> Result<AppStateData, String> {
    let mut data = state.data.lock().unwrap();
    let trimmed = content.trim().to_string();
    if trimmed.is_empty() {
        return Err("随手记内容不能为空".into());
    }

    // 如果未填写释义，自动从内置四六级词库检索匹配释义
    let mut final_trans = translation.trim().to_string();
    let mut final_pos = pos.trim().to_string();
    if final_trans.is_empty() {
        if let Some(found) = data
            .cards
            .iter()
            .find(|c| c.front.eq_ignore_ascii_case(&trimmed))
        {
            final_trans = found.back.clone();
            if final_pos.is_empty() {
                final_pos = found.pos.clone().unwrap_or_else(|| "vocab".into());
            }
        }
    }

    let id = format!("jot-{}", Uuid::new_v4());
    let item = QuickJotItem {
        id: id.clone(),
        content: trimmed.clone(),
        translation: if final_trans.is_empty() {
            "随手记便签".into()
        } else {
            final_trans.clone()
        },
        pos: if final_pos.is_empty() {
            "随手记".into()
        } else {
            final_pos.clone()
        },
        tag: if tag.trim().is_empty() {
            "#随手记".into()
        } else {
            tag
        },
        created_at: Local::now().format("%Y-%m-%d %H:%M").to_string(),
        pinned: true,
        promoted_to_deck: also_add_to_deck,
    };

    data.quick_jots.insert(0, item);

    if also_add_to_deck {
        data.cards.insert(
            0,
            MemoryCard {
                id: format!("custom-{}", Uuid::new_v4()),
                deck_id: "quick-jot-deck".into(),
                group_name: "随手记精选".into(),
                kind: CardKind::Note,
                front: trimmed,
                back: final_trans,
                pos: Some(final_pos),
                phonetic: None,
                note: Some("来自大屏角落「随手记」气泡窗".into()),
                tags: vec!["随手记".into()],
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
            },
        );
    }

    state.engine.save(&data)?;
    Ok(data.clone())
}

#[tauri::command]
fn delete_quick_jot(
    state: State<'_, AppState>,
    jot_id: String,
) -> Result<AppStateData, String> {
    let mut data = state.data.lock().unwrap();
    data.quick_jots.retain(|j| j.id != jot_id);
    state.engine.save(&data)?;
    Ok(data.clone())
}

/// 设置并持久化本地 Obsidian 词库目录路径
#[tauri::command]
fn set_obsidian_vault_path(
    state: State<'_, AppState>,
    vault_dir: String,
) -> Result<AppStateData, String> {
    let mut data = state.data.lock().unwrap();
    set_vault_path_in_state(&mut data, &vault_dir)?;
    state.engine.save(&data)?;
    Ok(data.clone())
}

/// 一键同步本地 Obsidian 知识库中的《六级单词.md》与《四级单词.md》
#[tauri::command]
fn sync_obsidian_vault(
    state: State<'_, AppState>,
    vault_dir: Option<String>,
) -> Result<AppStateData, String> {
    let mut data = state.data.lock().unwrap();
    sync_vault_into_state(&mut data, vault_dir.as_deref())?;
    state.engine.save(&data)?;
    Ok(data.clone())
}

/// 切换大屏角落「随手记」悬浮气泡窗显示/隐藏与置顶
#[tauri::command]
fn toggle_bubble_window(app: AppHandle) -> Result<bool, String> {
    if let Some(win) = app.get_webview_window("bubble") {
        let is_visible = win.is_visible().unwrap_or(false);
        if is_visible {
            let _ = win.hide();
            Ok(false)
        } else {
            let _ = win.show();
            let _ = win.set_always_on_top(true);
            let _ = win.set_focus();
            Ok(true)
        }
    } else {
        Err("未找到随手记气泡窗口实例".into())
    }
}

pub fn run() {
    let engine = StorageEngine::new();
    let initial_data = engine.load_or_init();

    tauri::Builder::default()
        .manage(AppState {
            engine,
            data: Mutex::new(initial_data),
        })
        .setup(|app| {
            // 为主窗口与角落随手记气泡窗启用 Windows 10/11 原生 Acrylic 亚克力毛玻璃效果
            #[cfg(target_os = "windows")]
            {
                use window_vibrancy::apply_acrylic;
                if let Some(main_win) = app.get_webview_window("main") {
                    let _ = apply_acrylic(&main_win, Some((13, 17, 26, 200)));
                }
                if let Some(bubble_win) = app.get_webview_window("bubble") {
                    let _ = apply_acrylic(&bubble_win, Some((15, 20, 32, 185)));
                    let _ = bubble_win.set_always_on_top(true);
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_app_state,
            set_scheduler,
            review_card,
            preview_card_intervals,
            get_study_analytics,
            get_workload_forecast,
            get_deck_health_report,
            export_deck_health_report,
            export_cards,
            import_cards,
            toggle_star_card,
            add_quick_jot,
            delete_quick_jot,
            set_obsidian_vault_path,
            sync_obsidian_vault,
            toggle_bubble_window
        ])
        .run(tauri::generate_context!())
        .expect("启动 LexiGlass 失败");
}
