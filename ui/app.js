/**
 * 琉璃记 (LexiGlass v0.3.0) — 前端状态机与 Rust Tauri v2 双模桥接引擎
 * - 支持在 Tauri v2 原生 Rust 宿主中调用后端 IPC 命令（FSRS-5 / SM-2 / 365天分析 / JSON·CSV·Anki TSV 导入导出）
 * - 支持直接双击启动时通过 localStorage + BroadcastChannel 实时多窗口同步（完整内置同口径 FSRS-5 与分析引擎）
 */
(function () {
  const STORAGE_KEY = "LEXIGLASS_STATE_V1";
  const syncChannel = typeof BroadcastChannel !== "undefined" ? new BroadcastChannel("lexiglass_sync") : null;
  const isTauri = Boolean(window.__TAURI__ && window.__TAURI__.core);

  // ===== FSRS-5 默认 19 权重（与 Rust fsrs.rs 完全对齐） =====
  const FSRS_W = [
    0.40255, 1.18385, 3.173, 15.69105, 7.1949, 0.5345, 1.4604, 0.0046,
    1.54575, 0.1192, 1.01925, 1.9395, 0.11, 0.29605, 2.2698, 0.2315,
    2.9898, 0.51655, 0.6621
  ];
  const FSRS_FACTOR = 19 / 81;
  const FSRS_DECAY = -0.5;
  const FSRS_RETENTION = 0.9;

  const DEFAULT_DECKS = [
    { id: "cet6-core", name: "CET-6 六级核心必考 1000 词", subtitle: "50组完整版 · 含真题搭配与亮点词 ★", icon: "🎓", category: "vocab" },
    { id: "cet4-core", name: "CET-4 四级高频核心词库", subtitle: "27组共 528 词 · 夯实四级词汇基础", icon: "📘", category: "vocab" },
    { id: "tech-notes", name: "嵌入式 Linux & C语言 & 架构卡", subtitle: "记命令、记指针考点、记Rust/系统架构", icon: "⚡", category: "tech" },
    { id: "quick-jot-deck", name: "随手记 · 生词与灵感收件箱", subtitle: "大屏角落气泡窗随手录入的词条与笔记", icon: "🫧", category: "custom" }
  ];

  function todayIso() {
    const now = new Date();
    const y = now.getFullYear();
    const m = String(now.getMonth() + 1).padStart(2, "0");
    const d = String(now.getDate()).padStart(2, "0");
    return `${y}-${m}-${d}`;
  }

  function addDaysIso(baseIso, days) {
    const dt = new Date(`${baseIso}T00:00:00`);
    dt.setDate(dt.getDate() + days);
    const y = dt.getFullYear();
    const m = String(dt.getMonth() + 1).padStart(2, "0");
    const d = String(dt.getDate()).padStart(2, "0");
    return `${y}-${m}-${d}`;
  }

  function diffDaysIso(fromIso, toIso) {
    if (!fromIso || !toIso) return 0;
    const a = new Date(`${fromIso}T00:00:00`);
    const b = new Date(`${toIso}T00:00:00`);
    return Math.round((b - a) / 86400000);
  }

  function ensureCardDefaults(c) {
    return {
      ease_factor: 2.5,
      repetitions: 0,
      interval: 0,
      stability: 0,
      difficulty: 0,
      elapsed_days: 0,
      scheduled_days: 0,
      retrievability: 1.0,
      lapses: 0,
      last_review: null,
      next_review: null,
      tags: [],
      ...c
    };
  }

  function createInitialState() {
    const builtin = (window.LEXIGLASS_BUILTIN_CARDS || []).map(ensureCardDefaults);
    const initialJots = [
      { id: "jot-init-1", content: "unprecedented", translation: "adj. 史无前例的；空前的（六级作文首段高频词）", pos: "adj.", tag: "#六级生词", created_at: "刚刚" },
      { id: "jot-init-2", content: "address the climate crisis", translation: "熟词僻义：address 作动词意为「应对、着手解决」而非地址", pos: "v.", tag: "#熟词僻义", created_at: "刚刚" },
      { id: "jot-init-3", content: "ss -tulpn | grep :8090", translation: "Linux 快速查看端口监听与对应进程 PID", pos: "Linux", tag: "#Linux与C语言", created_at: "刚刚" }
    ];
    return {
      decks: DEFAULT_DECKS,
      cards: builtin,
      quick_jots: initialJots,
      daily_reviewed_count: 0,
      streak_days: 1,
      last_study_date: todayIso(),
      obsidian_vault_path: null,
      scheduler: "fsrs",
      review_logs: []
    };
  }

  function loadAppState() {
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (raw) {
        const parsed = JSON.parse(raw);
        if (parsed && Array.isArray(parsed.cards) && parsed.cards.length >= 1) {
          parsed.cards = parsed.cards.map(ensureCardDefaults);
          if (!parsed.scheduler) parsed.scheduler = "fsrs";
          if (!Array.isArray(parsed.review_logs)) parsed.review_logs = [];
          if (!Array.isArray(parsed.decks) || !parsed.decks.length) parsed.decks = DEFAULT_DECKS;
          return parsed;
        }
      }
    } catch (e) {
      console.warn("读取本地缓存状态失败，使用内置词库初始化:", e);
    }
    const fresh = createInitialState();
    saveAppState(fresh, false);
    return fresh;
  }

  function saveAppState(nextState, broadcast = true) {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(nextState));
      if (broadcast && syncChannel) {
        syncChannel.postMessage({ type: "sync" });
      }
    } catch (e) {
      console.error("保存状态失败:", e);
    }
  }

  // ===== 前端 FSRS-5 & SM-2 调度实现（浏览器离线模式使用） =====
  function fsrsForgettingCurve(elapsed, s) {
    if (s <= 0) return 0;
    return Math.min(1, Math.max(0, Math.pow(1 + (FSRS_FACTOR * Math.max(0, elapsed)) / s, FSRS_DECAY)));
  }

  function fsrsNextInterval(s) {
    if (s <= 0) return 1;
    const raw = (s / FSRS_FACTOR) * (Math.pow(FSRS_RETENTION, 1 / FSRS_DECAY) - 1);
    return Math.min(36500, Math.max(1, Math.round(raw)));
  }

  function fsrsInitD(g) {
    return Math.min(10, Math.max(1, FSRS_W[4] - Math.exp(FSRS_W[5] * (g - 1)) + 1));
  }

  function fsrsNextD(d, g) {
    const delta = -FSRS_W[6] * (g - 3);
    const nextD = d + delta * ((10 - d) / 9);
    const d0Easy = fsrsInitD(4);
    return Math.min(10, Math.max(1, FSRS_W[7] * d0Easy + (1 - FSRS_W[7]) * nextD));
  }

  function applyFsrsLocal(card, grade, today) {
    if ((card.stability || 0) <= 0 && ((card.interval || 0) > 0 || (card.repetitions || 0) > 0)) {
      card.stability = Math.max(0.5, card.interval || 1);
      card.difficulty = Math.min(10, Math.max(1, 10 - ((card.ease_factor || 2.5) - 1.3) * 4));
    }

    const isFirst = (card.stability || 0) <= 0 && (card.repetitions || 0) === 0;
    if (isFirst) {
      card.elapsed_days = 0;
      card.stability = Math.max(0.1, FSRS_W[Math.min(3, Math.max(0, grade - 1))]);
      card.difficulty = fsrsInitD(grade);
      card.retrievability = 1.0;
      if (grade === 1) {
        card.lapses = (card.lapses || 0) + 1;
        card.repetitions = 0;
        card.scheduled_days = 0;
        card.status = "learning";
      } else if (grade === 2) {
        card.repetitions = 1;
        card.scheduled_days = Math.min(2, fsrsNextInterval(card.stability));
        card.status = "learning";
      } else if (grade === 3) {
        card.repetitions = 1;
        card.scheduled_days = fsrsNextInterval(card.stability);
        card.status = "review";
      } else {
        card.repetitions = 1;
        card.scheduled_days = Math.max(4, fsrsNextInterval(card.stability));
        card.status = card.scheduled_days >= 14 ? "mastered" : "review";
      }
    } else {
      const elapsed = card.last_review ? Math.max(0, diffDaysIso(card.last_review, today)) : (card.elapsed_days || 0);
      const r = fsrsForgettingCurve(elapsed, card.stability);
      card.elapsed_days = elapsed;
      card.retrievability = Math.round(r * 10000) / 10000;

      const newD = fsrsNextD(Math.max(1, card.difficulty || 5), grade);
      let newS;
      if (elapsed === 0) {
        newS = Math.max(0.1, card.stability * Math.exp(FSRS_W[17] * (grade - 3 + FSRS_W[18])));
      } else if (grade === 1) {
        const post =
          FSRS_W[11] *
          Math.pow(newD, -FSRS_W[12]) *
          (Math.pow(card.stability + 1, FSRS_W[13]) - 1) *
          Math.exp(FSRS_W[14] * (1 - r));
        newS = Math.max(0.1, Math.min(card.stability, post));
      } else {
        const hardPen = grade === 2 ? FSRS_W[15] : 1;
        const easyBon = grade === 4 ? FSRS_W[16] : 1;
        const factor =
          Math.exp(FSRS_W[8]) *
          (11 - newD) *
          Math.pow(card.stability, -FSRS_W[9]) *
          (Math.exp(FSRS_W[10] * (1 - r)) - 1) *
          hardPen *
          easyBon;
        newS = Math.max(0.1, card.stability * (1 + factor));
      }

      card.difficulty = Math.round(newD * 10000) / 10000;
      card.stability = Math.round(newS * 10000) / 10000;

      if (grade === 1) {
        card.lapses = (card.lapses || 0) + 1;
        card.repetitions = 0;
        card.scheduled_days = 0;
        card.status = "learning";
      } else if (grade === 2) {
        card.repetitions = (card.repetitions || 0) + 1;
        card.scheduled_days = Math.max(1, fsrsNextInterval(card.stability));
        card.status = "review";
      } else if (grade === 3) {
        card.repetitions = (card.repetitions || 0) + 1;
        card.scheduled_days = fsrsNextInterval(card.stability);
        card.status = card.scheduled_days >= 21 ? "mastered" : "review";
      } else {
        card.repetitions = (card.repetitions || 0) + 1;
        card.scheduled_days = Math.max(fsrsNextInterval(card.stability), 2);
        card.status = card.scheduled_days >= 14 ? "mastered" : "review";
      }
    }

    card.interval = card.scheduled_days;
    card.last_review = today;
    card.next_review = addDaysIso(today, card.scheduled_days);
  }

  function applySm2Local(card, grade, today) {
    if (grade < 3) {
      if (grade === 1) card.lapses = (card.lapses || 0) + 1;
      card.repetitions = 0;
      card.interval = grade === 1 ? 0 : 1;
      card.status = "learning";
    } else {
      card.repetitions = (card.repetitions || 0) + 1;
      if (card.repetitions === 1) card.interval = 1;
      else if (card.repetitions === 2) card.interval = 3;
      else if (card.repetitions === 3) card.interval = 7;
      else card.interval = Math.round((card.interval || 7) * (card.ease_factor || 2.5));
      card.status = grade === 4 || card.interval >= 14 ? "mastered" : "review";
    }
    const ef = (card.ease_factor || 2.5) + (0.1 - (5 - grade) * (0.08 + (5 - grade) * 0.02));
    card.ease_factor = Math.max(1.3, Math.round(ef * 100) / 100);
    card.scheduled_days = card.interval;
    card.last_review = today;
    card.next_review = addDaysIso(today, card.interval);
  }

  function previewIntervalsLocal(card, scheduler) {
    const today = todayIso();
    const sim = (g) => {
      const clone = { ...card };
      if (scheduler === "sm2") applySm2Local(clone, g, today);
      else applyFsrsLocal(clone, g, today);
      return clone.scheduled_days ?? clone.interval ?? 0;
    };
    return {
      scheduler,
      again_days: sim(1),
      hard_days: sim(2),
      good_days: sim(3),
      easy_days: sim(4)
    };
  }

  function formatDaysLabel(days, fallback) {
    if (days <= 0) return fallback || "立即重现";
    if (days === 1) return "1 天后";
    if (days < 30) return `${days} 天后`;
    const months = (days / 30).toFixed(1).replace(/\.0$/, "");
    return `${months} 个月后`;
  }

  // ===== 本地学习热力图与分析计算（与 Rust analytics.rs 同口径） =====
  function computeAnalyticsLocal(state) {
    const today = todayIso();
    const logs = Array.isArray(state.review_logs) ? state.review_logs : [];
    const dailyCounts = new Map();
    let passAll = 0;
    let total30 = 0;
    let pass30 = 0;
    const cutoff30 = addDaysIso(today, -29);

    for (const log of logs) {
      if (!log || !log.date) continue;
      dailyCounts.set(log.date, (dailyCounts.get(log.date) || 0) + 1);
      const passed = Number(log.grade) >= 3;
      if (passed) passAll++;
      if (log.date >= cutoff30 && log.date <= today) {
        total30++;
        if (passed) pass30++;
      }
    }

    const heatmap_365 = [];
    for (let offset = 364; offset >= 0; offset--) {
      const dt = addDaysIso(today, -offset);
      const cnt = dailyCounts.get(dt) || 0;
      const lvl = cnt === 0 ? 0 : cnt <= 4 ? 1 : cnt <= 14 ? 2 : cnt <= 29 ? 3 : 4;
      heatmap_365.push({ date: dt, count: cnt, level: lvl });
    }

    // Streak 计算
    const dates = Array.from(dailyCounts.keys()).sort();
    let longest = 0;
    let run = 0;
    for (let i = 0; i < dates.length; i++) {
      if (i > 0 && diffDaysIso(dates[i - 1], dates[i]) === 1) run++;
      else run = 1;
      if (run > longest) longest = run;
    }

    let current = 0;
    let anchor = dailyCounts.has(today) ? today : dailyCounts.has(addDaysIso(today, -1)) ? addDaysIso(today, -1) : null;
    while (anchor && dailyCounts.has(anchor)) {
      current++;
      anchor = addDaysIso(anchor, -1);
    }

    // 7 天预测
    const buckets = [0, 0, 0, 0, 0, 0, 0];
    const dueByDeck = new Map();
    for (const c of state.cards) {
      if (c.next_review) {
        const diff = diffDaysIso(today, c.next_review);
        if (diff <= 0) {
          buckets[0]++;
          dueByDeck.set(c.deck_id, (dueByDeck.get(c.deck_id) || 0) + 1);
        } else if (diff < 7) {
          buckets[diff]++;
        }
      } else if (c.status === "learning") {
        buckets[0]++;
        dueByDeck.set(c.deck_id, (dueByDeck.get(c.deck_id) || 0) + 1);
      }
    }

    const forecast_7d = buckets.map((cnt, idx) => ({
      date: addDaysIso(today, idx),
      due_count: cnt
    }));

    const deck_mastery = (state.decks || []).map(d => {
      const cards = state.cards.filter(c => c.deck_id === d.id);
      const total = cards.length;
      const mastered = cards.filter(c => c.status === "mastered").length;
      const review = cards.filter(c => c.status === "review").length;
      const learning = cards.filter(c => c.status === "learning").length;
      const newCnt = cards.filter(c => c.status === "new" || !c.status).length;
      return {
        deck_id: d.id,
        deck_name: d.name,
        total,
        new_count: newCnt,
        learning_count: learning,
        review_count: review,
        mastered_count: mastered,
        due_today: dueByDeck.get(d.id) || 0,
        mastery_pct: total > 0 ? Math.round((mastered / total) * 1000) / 10 : 0
      };
    });

    const retention_rate = logs.length > 0 ? Math.round((passAll / logs.length) * 1000) / 10 : 100.0;
    const retention_30d = total30 > 0 ? Math.round((pass30 / total30) * 1000) / 10 : retention_rate;

    return {
      scheduler: state.scheduler || "fsrs",
      total_reviews: logs.length,
      today_reviews: dailyCounts.get(today) || 0,
      current_streak: current,
      longest_streak: longest,
      retention_rate,
      retention_30d,
      due_today_total: buckets[0],
      heatmap_365,
      deck_mastery,
      forecast_7d
    };
  }

  // ===== 浏览器端 CSV / Anki TSV / JSON 导入导出回退实现 =====
  function escapeCsvCell(v) {
    const s = String(v ?? "");
    return /[",\r\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
  }

  function parseCsvRows(text) {
    const cleaned = text.replace(/^\uFEFF/, "");
    const rows = [];
    let row = [];
    let field = "";
    let inQuotes = false;
    for (let i = 0; i < cleaned.length; i++) {
      const ch = cleaned[i];
      if (inQuotes) {
        if (ch === '"') {
          if (cleaned[i + 1] === '"') {
            field += '"';
            i++;
          } else {
            inQuotes = false;
          }
        } else {
          field += ch;
        }
      } else if (ch === '"' && field === "") {
        inQuotes = true;
      } else if (ch === ",") {
        row.push(field);
        field = "";
      } else if (ch === "\r" || ch === "\n") {
        if (ch === "\r" && cleaned[i + 1] === "\n") i++;
        row.push(field);
        field = "";
        if (row.some(c => c.trim() !== "")) rows.push(row);
        row = [];
      } else {
        field += ch;
      }
    }
    if (field !== "" || row.length > 0) {
      row.push(field);
      if (row.some(c => c.trim() !== "")) rows.push(row);
    }
    return rows;
  }

  function exportCardsLocal(state, format, deckId) {
    const cards = deckId && deckId !== "all"
      ? state.cards.filter(c => c.deck_id === deckId)
      : state.cards;

    if (format === "json") {
      return JSON.stringify({
        schema_version: "lexiglass-backup-v3",
        deck_id: deckId && deckId !== "all" ? deckId : null,
        cards
      }, null, 2);
    }
    if (format === "csv") {
      const lines = ["deck_id,group_name,kind,front,back,pos,phonetic,note,tags,starred"];
      for (const c of cards) {
        lines.push([
          c.deck_id, c.group_name || "", c.kind || "vocab", c.front, c.back,
          c.pos || "", c.phonetic || "", c.note || "", (c.tags || []).join(";"),
          c.starred ? "true" : "false"
        ].map(escapeCsvCell).join(","));
      }
      return lines.join("\n") + "\n";
    }
    // Anki TSV
    const out = ["#separator:tab", "#html:true", "#columns:Front\tBack\tTags"];
    for (const c of cards) {
      const f = String(c.front || "").replace(/\t/g, "    ").replace(/\r?\n/g, "<br>");
      let bRaw = c.back || "";
      if (c.pos) bRaw = `[${c.pos}] ${bRaw}`;
      if (c.note) bRaw += `\n${c.note}`;
      const b = bRaw.replace(/\t/g, "    ").replace(/\r?\n/g, "<br>");
      const tags = [...(c.tags || []).map(t => t.replace(/\s+/g, "_"))];
      if (c.starred && !tags.includes("starred")) tags.push("starred");
      out.push(`${f}\t${b}\t${tags.join(" ")}`);
    }
    return out.join("\n") + "\n";
  }

  function importCardsLocal(state, format, defaultDeckId, payload, overwrite) {
    let incoming = [];
    if (format === "json") {
      const parsed = JSON.parse(payload.replace(/^\uFEFF/, ""));
      const list = Array.isArray(parsed) ? parsed : Array.isArray(parsed.cards) ? parsed.cards : null;
      if (!list) throw new Error("JSON 备份格式无效");
      incoming = list.map(c => ensureCardDefaults({ ...c, deck_id: c.deck_id || defaultDeckId }));
    } else if (format === "csv") {
      const rows = parseCsvRows(payload);
      if (!rows.length) throw new Error("CSV 内容为空");
      const headers = rows[0].map(h => h.trim().toLowerCase());
      const hasHeader = headers.includes("front") || headers.includes("back") || headers.includes("word");
      const dataRows = hasHeader ? rows.slice(1) : rows;
      const idx = (name) => headers.indexOf(name);
      for (const r of dataRows) {
        const front = (hasHeader ? r[idx("front") >= 0 ? idx("front") : idx("word")] : r[0] || "").trim();
        const back = (hasHeader ? r[idx("back") >= 0 ? idx("back") : idx("meaning")] : r[1] || "").trim();
        if (!front || !back) continue;
        const deckId = (hasHeader && idx("deck_id") >= 0 ? r[idx("deck_id")] : "").trim() || defaultDeckId;
        incoming.push(ensureCardDefaults({
          id: "imp-" + Date.now() + "-" + Math.random().toString(36).slice(2, 7),
          deck_id: deckId,
          group_name: (hasHeader && idx("group_name") >= 0 ? r[idx("group_name")] : "").trim() || "导入词卡",
          kind: (hasHeader && idx("kind") >= 0 ? r[idx("kind")] : "vocab").trim() || "vocab",
          front,
          back,
          pos: (hasHeader && idx("pos") >= 0 ? r[idx("pos")] : (!hasHeader ? r[2] : ""))?.trim() || null,
          note: (hasHeader && idx("note") >= 0 ? r[idx("note")] : (!hasHeader ? r[3] : ""))?.trim() || null,
          tags: hasHeader && idx("tags") >= 0 && r[idx("tags")] ? r[idx("tags")].split(/[;\s]+/).filter(Boolean) : [],
          starred: hasHeader && idx("starred") >= 0 && ["true", "1", "yes", "★"].includes((r[idx("starred")] || "").trim().toLowerCase()),
          status: "new"
        }));
      }
    } else {
      // Anki TSV
      const lines = payload.replace(/^\uFEFF/, "").split(/\r?\n/);
      for (const raw of lines) {
        if (!raw.trim() || raw.startsWith("#")) continue;
        const cols = raw.split("\t");
        if (cols.length < 2) continue;
        const front = cols[0].replace(/<br\s*\/?>/gi, "\n").trim();
        const back = cols[1].replace(/<br\s*\/?>/gi, "\n").trim();
        if (!front || !back) continue;
        const tags = (cols[2] || "").split(/\s+/).filter(Boolean);
        incoming.push(ensureCardDefaults({
          id: "imp-" + Date.now() + "-" + Math.random().toString(36).slice(2, 7),
          deck_id: defaultDeckId,
          group_name: "Anki导入",
          kind: "vocab",
          front,
          back,
          tags,
          starred: tags.some(t => t.toLowerCase() === "starred"),
          status: "new"
        }));
      }
      if (!incoming.length) throw new Error("未解析到有效的 Anki TSV 卡片（每行需以 Tab 分隔）");
    }

    const indexMap = new Map();
    state.cards.forEach((c, i) => indexMap.set(`${c.deck_id}::${(c.front || "").trim().toLowerCase()}`, i));
    let imported = 0;
    let updated = 0;
    let skipped_duplicates = 0;

    for (const card of incoming) {
      const key = `${card.deck_id}::${card.front.trim().toLowerCase()}`;
      if (indexMap.has(key)) {
        if (overwrite) {
          const old = state.cards[indexMap.get(key)];
          old.back = card.back;
          if (card.pos) old.pos = card.pos;
          if (card.note) old.note = card.note;
          if (card.tags && card.tags.length) old.tags = card.tags;
          old.starred = old.starred || card.starred;
          updated++;
        } else {
          skipped_duplicates++;
        }
      } else {
        indexMap.set(key, state.cards.length);
        state.cards.push(card);
        imported++;
      }
    }
    return { format, imported, updated, skipped_duplicates, total_cards_after: state.cards.length };
  }

  let appState = loadAppState();
  let currentDeckId = "cet6-core";
  let currentGroup = "第1组";
  let currentFilter = "all";
  let currentMode = "flashcard";
  let currentIndex = 0;
  let isFlipped = false;
  let maskMeaning = false;
  let maskWord = false;
  let tickerIndex = 0;

  function getFilteredCards() {
    if (currentDeckId === "quick-jot-deck") {
      const jotCards = appState.cards.filter(c => c.deck_id === "quick-jot-deck");
      const virtualFromJots = (appState.quick_jots || []).map(j => ({
        id: j.id,
        deck_id: "quick-jot-deck",
        group_name: j.tag || "随手记",
        kind: "note",
        front: j.content,
        back: j.translation,
        pos: j.pos || j.tag || "随手记",
        starred: true,
        status: "new",
        interval: 0,
        note: "记录时间：" + (j.created_at || "今日")
      }));
      return [...jotCards, ...virtualFromJots];
    }

    return appState.cards.filter(c => {
      if (c.deck_id !== currentDeckId) return false;
      if (currentGroup !== "all" && c.group_name !== currentGroup) return false;
      if (currentFilter === "starred" && !c.starred) return false;
      if (currentFilter === "learning" && c.status !== "learning") return false;
      if (currentFilter === "mastered" && c.status !== "mastered") return false;
      return true;
    });
  }

  function speakWord(text) {
    if (!("speechSynthesis" in window) || !text) return;
    window.speechSynthesis.cancel();
    const clean = text.replace(/★/g, "").trim();
    const utter = new SpeechSynthesisUtterance(clean);
    utter.lang = /^[a-zA-Z0-9\s\-\.,'\/]+$/.test(clean) ? "en-US" : "zh-CN";
    utter.rate = 0.94;
    window.speechSynthesis.speak(utter);
  }

  function renderSchedulerControls() {
    const sched = appState.scheduler || "fsrs";
    document.querySelectorAll("#schedulerToggle .sched-opt").forEach(btn => {
      btn.classList.toggle("active", btn.dataset.sched === sched);
    });
    const sel = document.getElementById("settingsSchedulerSelect");
    if (sel) sel.value = sched;
  }

  function renderSidebar() {
    const container = document.getElementById("deckListContainer");
    container.innerHTML = appState.decks.map(d => {
      const count = d.id === "quick-jot-deck"
        ? (appState.quick_jots.length + appState.cards.filter(c => c.deck_id === d.id).length)
        : appState.cards.filter(c => c.deck_id === d.id).length;
      const activeCls = d.id === currentDeckId ? "active" : "";
      return `
        <div class="deck-item ${activeCls}" data-deck="${d.id}">
          <div class="deck-icon">${d.icon}</div>
          <div class="deck-info">
            <div class="deck-name">${d.name}</div>
            <div class="deck-meta">${count} 张卡片 · ${d.subtitle}</div>
          </div>
        </div>
      `;
    }).join("");

    container.querySelectorAll(".deck-item").forEach(el => {
      el.addEventListener("click", () => {
        currentDeckId = el.dataset.deck;
        currentIndex = 0;
        isFlipped = false;
        populateGroupSelect();
        renderAll();
      });
    });

    document.getElementById("statTodayCount").textContent = appState.daily_reviewed_count || 0;
    document.getElementById("statMasteredCount").textContent = appState.cards.filter(c => c.status === "mastered").length;
    document.getElementById("statStarredCount").textContent = appState.cards.filter(c => c.starred).length;
    document.getElementById("statJotCount").textContent = (appState.quick_jots || []).length;
  }

  function populateGroupSelect() {
    const select = document.getElementById("groupSelect");
    const deckCards = appState.cards.filter(c => c.deck_id === currentDeckId);
    const groups = [];
    deckCards.forEach(c => {
      if (c.group_name && !groups.includes(c.group_name)) groups.push(c.group_name);
    });

    select.innerHTML = [
      `<option value="all">全部组别 (${deckCards.length})</option>`,
      ...groups.map(g => {
        const cnt = deckCards.filter(c => c.group_name === g).length;
        return `<option value="${g}">${g} (${cnt}词)</option>`;
      })
    ].join("");

    if (groups.length > 0 && currentDeckId === "cet6-core" && groups.includes("第1组")) {
      currentGroup = "第1组";
      select.value = "第1组";
    } else {
      currentGroup = "all";
      select.value = "all";
    }
  }

  function renderFlashcard() {
    const list = getFilteredCards();
    const cardEl = document.getElementById("mainFlashcard");
    cardEl.classList.toggle("is-flipped", isFlipped);

    if (list.length === 0) {
      document.getElementById("cardFrontText").textContent = "当前筛选下暂无卡片";
      document.getElementById("cardBackWord").textContent = "暂无卡片";
      document.getElementById("cardBackMeaning").textContent = "请切换组别或点击右上角「➕ 新建记忆卡」";
      document.getElementById("cardProgressText").textContent = "0 / 0";
      return;
    }

    if (currentIndex >= list.length) currentIndex = 0;
    if (currentIndex < 0) currentIndex = list.length - 1;

    const card = list[currentIndex];
    document.getElementById("cardGroupBadge").textContent = card.group_name || "默认组";
    document.getElementById("cardPosBadge").textContent = card.pos || "card";
    document.getElementById("cardBackPosBadge").textContent = card.pos || "card";

    document.getElementById("cardStarBadge").style.display = card.starred ? "inline-block" : "none";

    const frontText = document.getElementById("cardFrontText");
    frontText.textContent = card.front;
    frontText.classList.toggle("starred", Boolean(card.starred));

    document.getElementById("cardBackWord").textContent = card.front + (card.starred ? " ★" : "");
    document.getElementById("cardBackMeaning").textContent = card.back;

    const noteEl = document.getElementById("cardBackNote");
    if (card.note) {
      noteEl.style.display = "block";
      noteEl.textContent = "💡 笔记/扩展：" + card.note;
    } else {
      noteEl.style.display = "none";
    }

    const statusMap = { new: "新卡片", learning: "🔥 待强化复习", review: "⏳ 复习巩固中", mastered: "✅ 已熟记掌握" };
    document.getElementById("cardProgressText").textContent = `${currentIndex + 1} / ${list.length}`;
    document.getElementById("cardStatusText").textContent = statusMap[card.status] || "新卡片";
    document.getElementById("cardIntervalBadge").textContent = card.interval > 0 ? `下次复习: ${card.interval}天后` : "今日首次学习";

    const sched = appState.scheduler || "fsrs";
    const footerEl = document.getElementById("cardSchedulerFooter");
    if (footerEl) {
      if (sched === "fsrs") {
        const sVal = Number(card.stability || 0).toFixed(1);
        const dVal = Number(card.difficulty || 0).toFixed(1);
        footerEl.textContent = card.stability > 0
          ? `FSRS-5 调度 · S=${sVal}d · D=${dVal} · R=${Math.round((card.retrievability || 1) * 100)}%`
          : "FSRS-5 自适应记忆调度";
      } else {
        footerEl.textContent = `SM-2 艾宾浩斯调度 · EF=${Number(card.ease_factor || 2.5).toFixed(2)}`;
      }
    }

    // 动态更新四档按钮预测间隔
    const prev = previewIntervalsLocal(card, sched);
    document.getElementById("rateSub1").textContent = formatDaysLabel(prev.again_days, "立即重现");
    document.getElementById("rateSub2").textContent = formatDaysLabel(prev.hard_days, "1天后");
    document.getElementById("rateSub3").textContent = formatDaysLabel(prev.good_days, "3天后");
    document.getElementById("rateSub4").textContent = formatDaysLabel(prev.easy_days, "已掌握");
  }

  function renderDictation() {
    const list = getFilteredCards();
    if (!list.length) return;
    const card = list[currentIndex % list.length];
    document.getElementById("dictPosBadge").textContent = `${card.group_name || ""} · ${card.pos || ""}`;
    document.getElementById("dictMeaningText").textContent = card.back;
    document.getElementById("dictFeedback").innerHTML = "";
  }

  function renderGridTable() {
    const list = getFilteredCards();
    const tbody = document.getElementById("vocabTableBody");
    tbody.innerHTML = list.slice(0, 200).map((c, idx) => {
      const statusBadge = c.status === "mastered"
        ? `<span style="color:var(--accent-emerald);">✅ 已掌握</span>`
        : c.status === "learning"
        ? `<span style="color:var(--accent-rose);">🔥 待复习</span>`
        : c.status === "review"
        ? `<span style="color:var(--accent-cyan);">⏳ 巩固中</span>`
        : `<span style="color:var(--text-muted);">未背</span>`;
      return `
        <tr>
          <td style="font-family:var(--font-mono); color:var(--text-muted);">${idx + 1}</td>
          <td class="${maskWord ? "masked-cell" : ""}" style="font-weight:700; color:#fff; cursor:pointer;" onclick="window.__speakCard('${c.front.replace(/'/g, "")}')">
            ${c.front} ${c.starred ? '<span style="color:var(--accent-amber);">★</span>' : ""}
          </td>
          <td><span class="pill-badge pos">${c.pos || "-"}</span></td>
          <td class="${maskMeaning ? "masked-cell" : ""}" style="color:var(--accent-cyan);">${c.back}</td>
          <td>${statusBadge}</td>
        </tr>
      `;
    }).join("");
  }

  async function renderAnalytics() {
    let data;
    if (isTauri) {
      try {
        data = await window.__TAURI__.core.invoke("get_study_analytics");
      } catch (_e) {
        data = computeAnalyticsLocal(appState);
      }
    } else {
      data = computeAnalyticsLocal(appState);
    }

    document.getElementById("anCurrentStreak").textContent = `${data.current_streak} 天`;
    document.getElementById("anLongestStreak").textContent = `${data.longest_streak} 天`;
    document.getElementById("anRetentionRate").textContent = `${data.retention_30d}% / ${data.retention_rate}%`;
    document.getElementById("anDueToday").textContent = String(data.due_today_total);
    document.getElementById("anHeatmapSummary").textContent =
      `近 365 天累计复习 ${data.total_reviews} 次 · 今日已完成 ${data.today_reviews} 次`;
    document.getElementById("anSchedulerBadge").textContent =
      (data.scheduler || appState.scheduler) === "sm2" ? "SM-2" : "FSRS-5";

    const hmGrid = document.getElementById("heatmapGrid");
    hmGrid.innerHTML = (data.heatmap_365 || []).map(day =>
      `<span class="hm-cell lvl-${day.level}" title="${day.date}: ${day.count} 次复习"></span>`
    ).join("");

    const maxDue = Math.max(1, ...(data.forecast_7d || []).map(f => f.due_count));
    document.getElementById("forecastBars").innerHTML = (data.forecast_7d || []).map((f, idx) => {
      const h = Math.max(6, Math.round((f.due_count / maxDue) * 100));
      const label = idx === 0 ? "今日" : f.date.slice(5);
      return `
        <div class="forecast-col" title="${f.date}: 待复习 ${f.due_count} 张">
          <span class="forecast-count">${f.due_count}</span>
          <div class="forecast-bar" style="height:${h}px;"></div>
          <span class="forecast-day">${label}</span>
        </div>
      `;
    }).join("");

    document.getElementById("deckMasteryList").innerHTML = (data.deck_mastery || []).map(dm => {
      const total = Math.max(1, dm.total);
      const pM = (dm.mastered_count / total) * 100;
      const pR = (dm.review_count / total) * 100;
      const pL = (dm.learning_count / total) * 100;
      return `
        <div class="deck-mastery-item">
          <div class="deck-mastery-head">
            <span>${dm.deck_name}</span>
            <span style="font-family:var(--font-mono); color:var(--text-secondary);">掌握 ${dm.mastery_pct}% · 待复习 ${dm.due_today} / 共 ${dm.total}</span>
          </div>
          <div class="deck-mastery-bar">
            <div class="seg-mastered" style="width:${pM.toFixed(1)}%;" title="已掌握 ${dm.mastered_count}"></div>
            <div class="seg-review" style="width:${pR.toFixed(1)}%;" title="巩固中 ${dm.review_count}"></div>
            <div class="seg-learning" style="width:${pL.toFixed(1)}%;" title="待强化 ${dm.learning_count}"></div>
          </div>
        </div>
      `;
    }).join("");
  }

  window.__speakCard = speakWord;

  function renderCornerBubble() {
    const jots = appState.quick_jots || [];
    document.getElementById("jotTotalBadge").textContent = `${jots.length} 条记录`;
    const listEl = document.getElementById("jotListContainer");
    listEl.innerHTML = jots.map(j => `
      <div class="jot-card">
        <div class="jot-card-main">
          <div class="jot-card-word">${j.content} <span class="pill-badge" style="font-size:10px; padding:1px 6px;">${j.tag || "#随手记"}</span></div>
          <div class="jot-card-trans">${j.translation}</div>
        </div>
        <div style="display:flex; gap:5px;">
          <button class="glass-btn" style="height:24px; padding:0 7px; font-size:11px;" title="朗读" onclick="window.__speakCard('${j.content.replace(/'/g, "")}')">🔊</button>
          <button class="glass-btn" style="height:24px; padding:0 7px; font-size:11px;" title="转为正式记忆闪卡" onclick="window.__promoteJot('${j.id}')">➕闪卡</button>
          <button class="glass-btn" style="height:24px; padding:0 7px; font-size:11px;" title="删除" onclick="window.__deleteJot('${j.id}')">✕</button>
        </div>
      </div>
    `).join("");

    const pool = appState.cards.filter(c => c.starred);
    if (pool.length > 0) {
      const item = pool[tickerIndex % pool.length];
      document.getElementById("tickerWord").textContent = `${item.front} ★`;
      document.getElementById("tickerMeaning").textContent = `${item.pos ? item.pos + " " : ""}${item.back}`;
    }
  }

  window.__deleteJot = function (jotId) {
    appState.quick_jots = (appState.quick_jots || []).filter(j => j.id !== jotId);
    saveAppState(appState);
    renderSidebar();
    renderCornerBubble();
  };

  window.__promoteJot = function (jotId) {
    const jot = (appState.quick_jots || []).find(j => j.id === jotId);
    if (!jot) return;
    appState.cards.unshift(ensureCardDefaults({
      id: "promoted-" + Date.now(),
      deck_id: "quick-jot-deck",
      group_name: "随手记精选",
      kind: "note",
      front: jot.content,
      back: jot.translation,
      pos: jot.tag || "随手记",
      starred: true,
      status: "new"
    }));
    saveAppState(appState);
    renderAll();
  };

  function renderAll() {
    renderSchedulerControls();
    renderSidebar();
    renderFlashcard();
    renderDictation();
    renderGridTable();
    renderCornerBubble();
    if (currentMode === "analytics") {
      renderAnalytics();
    }
  }

  async function switchScheduler(nextSched) {
    appState.scheduler = nextSched === "sm2" ? "sm2" : "fsrs";
    if (isTauri) {
      try {
        const rustState = await window.__TAURI__.core.invoke("set_scheduler", { scheduler: appState.scheduler });
        if (rustState && rustState.scheduler) appState.scheduler = rustState.scheduler;
      } catch (_e) {
        // fallback already set
      }
    }
    saveAppState(appState);
    renderAll();
  }

  async function handleRateCard(grade) {
    const list = getFilteredCards();
    if (!list.length) return;
    const current = list[currentIndex];
    const target = appState.cards.find(c => c.id === current.id);
    const today = todayIso();

    if (target) {
      if (isTauri) {
        try {
          const next = await window.__TAURI__.core.invoke("review_card", { cardId: target.id, grade });
          const updated = (next.cards || []).find(c => c.id === target.id);
          if (updated) Object.assign(target, updated);
          appState.daily_reviewed_count = next.daily_reviewed_count;
          appState.streak_days = next.streak_days;
          appState.review_logs = next.review_logs || appState.review_logs;
        } catch (_e) {
          if (appState.scheduler === "sm2") applySm2Local(target, grade, today);
          else applyFsrsLocal(target, grade, today);
          appState.daily_reviewed_count = (appState.daily_reviewed_count || 0) + 1;
          appState.review_logs.push({ date: today, card_id: target.id, deck_id: target.deck_id, grade, scheduler: appState.scheduler });
        }
      } else {
        if (appState.last_study_date !== today) {
          appState.daily_reviewed_count = 0;
          appState.last_study_date = today;
        }
        if (appState.scheduler === "sm2") applySm2Local(target, grade, today);
        else applyFsrsLocal(target, grade, today);
        appState.daily_reviewed_count = (appState.daily_reviewed_count || 0) + 1;
        appState.review_logs.push({
          date: today,
          card_id: target.id,
          deck_id: target.deck_id,
          grade,
          scheduler: appState.scheduler || "fsrs"
        });
      }
      saveAppState(appState);
    }

    isFlipped = false;
    currentIndex = (currentIndex + 1) % list.length;
    renderAll();
  }

  function triggerDownload(filename, text, mime) {
    const blob = new Blob([text], { type: mime });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
  }

  function bindEvents() {
    document.getElementById("mainFlashcard").addEventListener("click", (e) => {
      if (e.target.closest("button")) return;
      isFlipped = !isFlipped;
      renderFlashcard();
    });

    document.getElementById("speakWordBtn").addEventListener("click", (e) => {
      e.stopPropagation();
      const list = getFilteredCards();
      if (list[currentIndex]) speakWord(list[currentIndex].front);
    });
    document.getElementById("speakWordBackBtn").addEventListener("click", (e) => {
      e.stopPropagation();
      const list = getFilteredCards();
      if (list[currentIndex]) speakWord(list[currentIndex].front);
    });
    document.getElementById("toggleStarBtn").addEventListener("click", (e) => {
      e.stopPropagation();
      const list = getFilteredCards();
      if (!list[currentIndex]) return;
      const target = appState.cards.find(c => c.id === list[currentIndex].id);
      if (target) {
        target.starred = !target.starred;
        if (isTauri) window.__TAURI__.core.invoke("toggle_star_card", { cardId: target.id }).catch(() => {});
        saveAppState(appState);
        renderAll();
      }
    });

    document.getElementById("prevCardBtn").addEventListener("click", () => {
      const list = getFilteredCards();
      if (!list.length) return;
      isFlipped = false;
      currentIndex = (currentIndex - 1 + list.length) % list.length;
      renderFlashcard();
    });
    document.getElementById("nextCardBtn").addEventListener("click", () => {
      const list = getFilteredCards();
      if (!list.length) return;
      isFlipped = false;
      currentIndex = (currentIndex + 1) % list.length;
      renderFlashcard();
    });
    document.querySelectorAll(".rate-btn").forEach(btn => {
      btn.addEventListener("click", () => handleRateCard(Number(btn.dataset.grade)));
    });

    // 调度算法切换（顶部胶囊 + 设置弹窗）
    document.querySelectorAll("#schedulerToggle .sched-opt").forEach(btn => {
      btn.addEventListener("click", () => switchScheduler(btn.dataset.sched));
    });
    const schedSelect = document.getElementById("settingsSchedulerSelect");
    if (schedSelect) {
      schedSelect.addEventListener("change", (e) => switchScheduler(e.target.value));
    }

    // 模式切换 (3D闪卡 / 听写 / 词表 / 热力图与分析)
    document.querySelectorAll(".mode-tab").forEach(tab => {
      tab.addEventListener("click", () => {
        document.querySelectorAll(".mode-tab").forEach(t => t.classList.remove("active"));
        tab.classList.add("active");
        currentMode = tab.dataset.mode;
        document.getElementById("flashcardPanel").style.display = currentMode === "flashcard" ? "flex" : "none";
        document.getElementById("dictationPanel").classList.toggle("active", currentMode === "dictation");
        document.getElementById("gridPanel").classList.toggle("active", currentMode === "grid");
        document.getElementById("analyticsPanel").classList.toggle("active", currentMode === "analytics");
        renderAll();
      });
    });

    document.getElementById("groupSelect").addEventListener("change", (e) => {
      currentGroup = e.target.value;
      currentIndex = 0;
      isFlipped = false;
      renderAll();
    });
    document.getElementById("filterSelect").addEventListener("change", (e) => {
      currentFilter = e.target.value;
      currentIndex = 0;
      isFlipped = false;
      renderAll();
    });
    document.getElementById("shuffleCardsBtn").addEventListener("click", () => {
      const list = getFilteredCards();
      if (list.length > 1) {
        currentIndex = Math.floor(Math.random() * list.length);
        isFlipped = false;
        renderFlashcard();
      }
    });

    document.getElementById("dictSpeakBtn").addEventListener("click", () => {
      const list = getFilteredCards();
      if (list[currentIndex]) speakWord(list[currentIndex].front);
    });
    document.getElementById("dictHintBtn").addEventListener("click", () => {
      const list = getFilteredCards();
      if (!list[currentIndex]) return;
      const w = list[currentIndex].front;
      document.getElementById("dictInput").value = w.slice(0, Math.min(3, w.length));
      document.getElementById("dictInput").focus();
    });
    document.getElementById("dictInput").addEventListener("keydown", (e) => {
      if (e.key !== "Enter") return;
      const list = getFilteredCards();
      if (!list[currentIndex]) return;
      const targetWord = list[currentIndex].front.trim();
      const userVal = e.target.value.trim();
      const fb = document.getElementById("dictFeedback");
      if (userVal.toLowerCase() === targetWord.toLowerCase()) {
        fb.innerHTML = `<span style="color:var(--accent-emerald); font-weight:700;">✅ 拼写完全正确！(${targetWord}) — 正在进入下一词...</span>`;
        speakWord(targetWord);
        setTimeout(() => {
          e.target.value = "";
          currentIndex = (currentIndex + 1) % list.length;
          renderDictation();
        }, 900);
      } else {
        fb.innerHTML = `<span style="color:var(--accent-rose);">❌ 拼写有出入，正确答案：<strong style="color:#fff;">${targetWord}</strong></span>`;
        speakWord(targetWord);
      }
    });

    document.getElementById("maskMeaningBtn").addEventListener("click", () => {
      maskMeaning = !maskMeaning;
      renderGridTable();
    });
    document.getElementById("maskWordBtn").addEventListener("click", () => {
      maskWord = !maskWord;
      renderGridTable();
    });

    // 角落「随手记」气泡交互
    const popover = document.getElementById("bubblePopover");
    document.getElementById("toggleJotPopoverBtn").addEventListener("click", (e) => {
      e.stopPropagation();
      popover.classList.toggle("open");
      if (popover.classList.contains("open")) {
        document.getElementById("jotWordInput").focus();
      }
    });
    document.getElementById("closePopoverBtn").addEventListener("click", () => {
      popover.classList.remove("open");
    });
    document.getElementById("bubbleTickerArea").addEventListener("click", () => {
      const pool = appState.cards.filter(c => c.starred);
      if (pool.length) {
        const item = pool[tickerIndex % pool.length];
        speakWord(item.front);
        tickerIndex = (tickerIndex + 1) % pool.length;
        renderCornerBubble();
      }
    });

    document.getElementById("jotWordInput").addEventListener("input", (e) => {
      const val = e.target.value.trim().toLowerCase();
      if (!val) return;
      const found = appState.cards.find(c => c.front.toLowerCase() === val);
      if (found) {
        document.getElementById("jotTransInput").value = `${found.pos ? found.pos + " " : ""}${found.back}`;
      }
    });

    function submitQuickJot() {
      const wEl = document.getElementById("jotWordInput");
      const tEl = document.getElementById("jotTransInput");
      const tagEl = document.getElementById("jotTagSelect");
      const content = wEl.value.trim();
      if (!content) return;
      let trans = tEl.value.trim();
      if (!trans) {
        const found = appState.cards.find(c => c.front.toLowerCase() === content.toLowerCase());
        trans = found ? `${found.pos || ""} ${found.back}` : "随手记便签";
      }
      appState.quick_jots.unshift({
        id: "jot-" + Date.now(),
        content,
        translation: trans,
        pos: tagEl.value,
        tag: tagEl.value,
        created_at: new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
      });
      saveAppState(appState);
      wEl.value = "";
      tEl.value = "";
      renderSidebar();
      renderCornerBubble();
    }

    document.getElementById("saveJotBtn").addEventListener("click", submitQuickJot);
    document.getElementById("jotWordInput").addEventListener("keydown", e => { if (e.key === "Enter") submitQuickJot(); });
    document.getElementById("jotTransInput").addEventListener("keydown", e => { if (e.key === "Enter") submitQuickJot(); });

    function openStandaloneCornerBubble() {
      if (isTauri) {
        window.__TAURI__.core.invoke("toggle_bubble_window").catch(() => {});
        return;
      }
      const w = 365;
      const h = 450;
      const left = Math.max(0, window.screen.availWidth - w - 24);
      const top = Math.max(0, window.screen.availHeight - h - 48);
      window.open(
        "bubble.html",
        "LexiGlassCornerBubble",
        `width=${w},height=${h},left=${left},top=${top},menubar=no,toolbar=no,location=no,status=no,resizable=yes`
      );
    }

    document.getElementById("popoutBubbleWinBtn").addEventListener("click", openStandaloneCornerBubble);
    document.getElementById("openStandaloneBubbleBtn").addEventListener("click", openStandaloneCornerBubble);

    // Ctrl + K 全局搜索模态框
    const cmdModal = document.getElementById("cmdModal");
    const cmdInput = document.getElementById("cmdSearchInput");
    function openCmdPalette() {
      cmdModal.classList.add("show");
      cmdInput.value = "";
      cmdInput.focus();
      renderCmdResults("");
    }
    function renderCmdResults(q) {
      const kw = q.trim().toLowerCase();
      const matched = kw
        ? appState.cards.filter(c => c.front.toLowerCase().includes(kw) || c.back.toLowerCase().includes(kw)).slice(0, 30)
        : appState.cards.slice(0, 15);
      document.getElementById("cmdSearchResults").innerHTML = matched.map(c => `
        <div class="jot-card" style="cursor:pointer;" onclick="window.__jumpToCard('${c.id}')">
          <div class="jot-card-main">
            <div class="jot-card-word">${c.front} ${c.starred ? "★" : ""} <span class="pill-badge pos">${c.pos || ""}</span> <span class="pill-badge">${c.group_name || ""}</span></div>
            <div class="jot-card-trans">${c.back}</div>
          </div>
          <button class="glass-btn" style="height:26px;" onclick="event.stopPropagation(); window.__speakCard('${c.front.replace(/'/g, "")}')">🔊</button>
        </div>
      `).join("");
    }
    window.__jumpToCard = function (cardId) {
      const target = appState.cards.find(c => c.id === cardId);
      if (!target) return;
      currentDeckId = target.deck_id;
      populateGroupSelect();
      currentGroup = "all";
      document.getElementById("groupSelect").value = "all";
      currentFilter = "all";
      document.getElementById("filterSelect").value = "all";
      const list = getFilteredCards();
      currentIndex = Math.max(0, list.findIndex(c => c.id === cardId));
      isFlipped = false;
      cmdModal.classList.remove("show");
      renderAll();
    };
    document.getElementById("openCmdPaletteBtn").addEventListener("click", openCmdPalette);
    document.getElementById("closeCmdModalBtn").addEventListener("click", () => cmdModal.classList.remove("show"));
    cmdInput.addEventListener("input", e => renderCmdResults(e.target.value));

    // 新建任意记忆卡片模态框
    const addModal = document.getElementById("addCardModal");
    document.getElementById("openAddCardModalBtn").addEventListener("click", () => {
      const sel = document.getElementById("newCardDeckSelect");
      sel.innerHTML = appState.decks.map(d => `<option value="${d.id}">${d.icon} ${d.name}</option>`).join("");
      sel.value = currentDeckId;
      addModal.classList.add("show");
    });
    document.getElementById("closeAddCardModalBtn").addEventListener("click", () => addModal.classList.remove("show"));
    document.getElementById("confirmAddCardBtn").addEventListener("click", () => {
      const deckId = document.getElementById("newCardDeckSelect").value;
      const front = document.getElementById("newCardFront").value.trim();
      const pos = document.getElementById("newCardPos").value.trim() || "自定义";
      const back = document.getElementById("newCardBack").value.trim();
      const note = document.getElementById("newCardNote").value.trim();
      if (!front || !back) return;
      appState.cards.unshift(ensureCardDefaults({
        id: "user-" + Date.now(),
        deck_id: deckId,
        group_name: "自建卡片",
        kind: "note",
        front,
        back,
        pos,
        note: note || undefined,
        starred: true,
        status: "new"
      }));
      saveAppState(appState);
      document.getElementById("newCardFront").value = "";
      document.getElementById("newCardBack").value = "";
      document.getElementById("newCardNote").value = "";
      addModal.classList.remove("show");
      currentDeckId = deckId;
      populateGroupSelect();
      renderAll();
    });

    // ===== 导入 / 导出中心模态框 =====
    const ioModal = document.getElementById("ioModal");
    const ioStatusEl = document.getElementById("ioStatusMsg");
    function setIoStatus(msg, isError = false) {
      ioStatusEl.style.color = isError ? "var(--accent-rose)" : "var(--accent-emerald)";
      ioStatusEl.textContent = msg;
    }

    document.getElementById("openIoModalBtn").addEventListener("click", () => {
      const expSel = document.getElementById("exportDeckSelect");
      const impSel = document.getElementById("importDeckSelect");
      const deckOpts = appState.decks.map(d => `<option value="${d.id}">${d.icon} ${d.name}</option>`).join("");
      expSel.innerHTML = `<option value="all">📦 全部卡组 (${appState.cards.length} 张)</option>` + deckOpts;
      expSel.value = currentDeckId;
      impSel.innerHTML = deckOpts;
      impSel.value = currentDeckId;
      ioStatusEl.style.color = "var(--text-secondary)";
      ioStatusEl.textContent = "支持 JSON 完整备份、RFC 4180 CSV（含逗号/引号/换行转义）及 Anki TSV 制表符双向互通。";
      ioModal.classList.add("show");
    });
    document.getElementById("closeIoModalBtn").addEventListener("click", () => ioModal.classList.remove("show"));

    document.getElementById("runExportBtn").addEventListener("click", async () => {
      const deckId = document.getElementById("exportDeckSelect").value;
      const format = document.getElementById("exportFormatSelect").value;
      try {
        let output;
        if (isTauri) {
          output = await window.__TAURI__.core.invoke("export_cards", {
            format,
            deckId: deckId === "all" ? null : deckId
          });
        } else {
          output = exportCardsLocal(appState, format, deckId);
        }
        const ext = format === "json" ? "json" : format === "csv" ? "csv" : "tsv";
        const mime = format === "json" ? "application/json;charset=utf-8" : "text/plain;charset=utf-8";
        const filename = `lexiglass_${deckId}_${todayIso()}.${ext}`;
        triggerDownload(filename, format === "csv" ? "\uFEFF" + output : output, mime);
        setIoStatus(`✅ 已导出 ${filename}（${output.length} 字符）`);
      } catch (err) {
        setIoStatus(`❌ 导出失败：${err}`, true);
      }
    });

    const importFileInput = document.getElementById("importFileInput");
    document.getElementById("pickImportFileBtn").addEventListener("click", () => importFileInput.click());
    importFileInput.addEventListener("change", async (e) => {
      const file = (e.target.files || [])[0];
      if (!file) return;
      const lower = file.name.toLowerCase();
      const fmtSel = document.getElementById("importFormatSelect");
      if (lower.endsWith(".json")) fmtSel.value = "json";
      else if (lower.endsWith(".tsv") || lower.endsWith(".txt")) fmtSel.value = "anki_tsv";
      else fmtSel.value = "csv";
      document.getElementById("importPayloadInput").value = await file.text();
      setIoStatus(`已加载文件「${file.name}」，点击「✅ 执行导入」即可合并去重。`);
      importFileInput.value = "";
    });

    document.getElementById("runImportBtn").addEventListener("click", async () => {
      const deckId = document.getElementById("importDeckSelect").value;
      const format = document.getElementById("importFormatSelect").value;
      const payload = document.getElementById("importPayloadInput").value.trim();
      const overwrite = document.getElementById("importOverwriteCheck").checked;
      if (!payload) {
        setIoStatus("请先选择导入文件或粘贴卡片数据", true);
        return;
      }
      try {
        let report;
        if (isTauri) {
          report = await window.__TAURI__.core.invoke("import_cards", {
            format,
            deckId,
            payload,
            overwriteDuplicates: overwrite
          });
          const refreshed = await window.__TAURI__.core.invoke("get_app_state");
          if (refreshed && Array.isArray(refreshed.cards)) {
            appState.cards = refreshed.cards.map(ensureCardDefaults);
          }
        } else {
          report = importCardsLocal(appState, format, deckId, payload, overwrite);
        }
        saveAppState(appState);
        populateGroupSelect();
        renderAll();
        setIoStatus(
          `✅ 导入完成（${report.format}）：新增 ${report.imported} 张 · 更新 ${report.updated} 张 · 跳过重复 ${report.skipped_duplicates} 张（总计 ${report.total_cards_after} 张）`
        );
      } catch (err) {
        setIoStatus(`❌ 导入失败：${err.message || err}`, true);
      }
    });

    // Obsidian 词库目录设置与同步模态框
    const settingsModal = document.getElementById("settingsModal");
    const vaultInput = document.getElementById("obsidianVaultInput");
    const vaultStatusEl = document.getElementById("vaultSettingsStatus");
    const folderPicker = document.getElementById("vaultFolderPicker");

    function updateVaultSettingsStatus(customMsg, isError = false) {
      if (!vaultStatusEl) return;
      if (customMsg) {
        vaultStatusEl.style.color = isError ? "var(--accent-rose)" : "var(--accent-emerald)";
        vaultStatusEl.textContent = customMsg;
        return;
      }
      vaultStatusEl.style.color = "var(--text-secondary)";
      vaultStatusEl.textContent = appState.obsidian_vault_path
        ? `当前已绑定目录：${appState.obsidian_vault_path}`
        : "当前状态：未配置外部目录（使用内置词库）";
    }

    function parseObsidianMarkdownText(content, deckId, defaultTag) {
      const cards = [];
      let currentGroupName = "第1组";
      let inVocabGroups = false;
      let index = 0;

      for (const rawLine of content.split(/\r?\n/)) {
        const line = rawLine.trim();
        if (line.startsWith("## 第") && line.includes("组")) {
          currentGroupName = line.replace(/^#+/, "").trim();
          inVocabGroups = true;
          continue;
        }
        if (line.startsWith("# 一、") || line.startsWith("### 📋")) break;
        if (!inVocabGroups || !line.startsWith("|")) continue;

        const cols = line.replace(/^\|+|\|+$/g, "").split("|").map(c => c.trim());
        if (cols.length < 3) continue;
        const [rawWord, meaning, pos] = cols;
        if (rawWord === "单词/短语" || rawWord.startsWith(":") || rawWord.startsWith("-")) continue;

        const starred = rawWord.includes("★");
        const cleanWord = rawWord.replace(/★/g, "").trim();
        if (!cleanWord) continue;

        index += 1;
        cards.push(ensureCardDefaults({
          id: `${deckId}-${index}`,
          deck_id: deckId,
          group_name: currentGroupName,
          kind: "vocab",
          front: cleanWord,
          back: meaning,
          pos,
          tags: [defaultTag, currentGroupName],
          starred,
          status: "new"
        }));
      }
      return cards;
    }

    function mergeSyncedDeckCards(freshCards) {
      const hasCet6 = freshCards.some(c => c.deck_id === "cet6-core");
      const hasCet4 = freshCards.some(c => c.deck_id === "cet4-core");
      if (!hasCet6 && !hasCet4) return 0;

      appState.cards = appState.cards.filter(c => {
        if (hasCet6 && c.deck_id === "cet6-core") return false;
        if (hasCet4 && c.deck_id === "cet4-core") return false;
        return true;
      });
      const toMerge = freshCards.filter(c => c.deck_id === "cet6-core" || c.deck_id === "cet4-core");
      appState.cards.push(...toMerge.map(ensureCardDefaults));
      return toMerge.length;
    }

    document.getElementById("openSettingsModalBtn").addEventListener("click", () => {
      vaultInput.value = appState.obsidian_vault_path || "";
      renderSchedulerControls();
      updateVaultSettingsStatus();
      settingsModal.classList.add("show");
    });
    document.getElementById("closeSettingsModalBtn").addEventListener("click", () => settingsModal.classList.remove("show"));
    document.getElementById("pickVaultFolderBtn").addEventListener("click", () => folderPicker.click());

    folderPicker.addEventListener("change", async (e) => {
      const files = Array.from(e.target.files || []);
      if (!files.length) return;
      const firstRel = files[0].webkitRelativePath || files[0].name;
      const folderName = firstRel.includes("/") ? firstRel.split("/")[0] : firstRel;
      if (!vaultInput.value.trim()) vaultInput.value = folderName;

      const cet6File = files.find(f => f.name === "六级单词.md");
      const cet4File = files.find(f => f.name === "四级单词.md");
      if (!cet6File && !cet4File) {
        updateVaultSettingsStatus(`所选文件夹「${folderName}」中未找到《六级单词.md》或《四级单词.md》`, true);
        return;
      }

      const parsed = [];
      if (cet6File) parsed.push(...parseObsidianMarkdownText(await cet6File.text(), "cet6-core", "CET6"));
      if (cet4File) parsed.push(...parseObsidianMarkdownText(await cet4File.text(), "cet4-core", "CET4"));
      const mergedCount = mergeSyncedDeckCards(parsed);
      appState.obsidian_vault_path = vaultInput.value.trim() || folderName;
      saveAppState(appState);
      populateGroupSelect();
      renderAll();
      updateVaultSettingsStatus(`✅ 已从「${folderName}」导入 ${mergedCount} 张词卡`);
      folderPicker.value = "";
    });

    document.getElementById("saveVaultPathBtn").addEventListener("click", async () => {
      const dir = vaultInput.value.trim();
      if (!dir) {
        updateVaultSettingsStatus("请先输入有效的本地 Obsidian 词库文件夹路径", true);
        return;
      }
      if (isTauri) {
        try {
          const next = await window.__TAURI__.core.invoke("set_obsidian_vault_path", { vaultDir: dir });
          appState.obsidian_vault_path = next.obsidian_vault_path || dir;
          saveAppState(appState);
          updateVaultSettingsStatus(`✅ 已保存目录：${appState.obsidian_vault_path}`);
        } catch (err) {
          updateVaultSettingsStatus(`❌ 保存失败：${err}`, true);
        }
      } else {
        appState.obsidian_vault_path = dir;
        saveAppState(appState);
        updateVaultSettingsStatus(`✅ 已记录目录：${dir}（浏览器模式请使用「📂 选择文件夹」导入本地文件）`);
      }
    });

    document.getElementById("syncVaultBtn").addEventListener("click", async () => {
      const dir = vaultInput.value.trim();
      if (isTauri) {
        try {
          const next = await window.__TAURI__.core.invoke("sync_obsidian_vault", {
            vaultDir: dir ? dir : null
          });
          const syncedCount = mergeSyncedDeckCards(next.cards || []);
          appState.obsidian_vault_path = next.obsidian_vault_path || dir || appState.obsidian_vault_path;
          vaultInput.value = appState.obsidian_vault_path || "";
          saveAppState(appState);
          populateGroupSelect();
          renderAll();
          updateVaultSettingsStatus(`✅ 同步成功：已更新 ${syncedCount} 张词卡（目录：${appState.obsidian_vault_path}）`);
        } catch (err) {
          updateVaultSettingsStatus(`❌ ${err}`, true);
        }
      } else {
        folderPicker.click();
      }
    });

    if (isTauri) {
      window.__TAURI__.core.invoke("get_app_state").then((rustState) => {
        if (!rustState) return;
        if (rustState.obsidian_vault_path && !appState.obsidian_vault_path) {
          appState.obsidian_vault_path = rustState.obsidian_vault_path;
        }
        if (rustState.scheduler) {
          appState.scheduler = rustState.scheduler;
        }
        if (Array.isArray(rustState.review_logs) && rustState.review_logs.length > appState.review_logs.length) {
          appState.review_logs = rustState.review_logs;
        }
        saveAppState(appState, false);
        renderAll();
      }).catch(() => {});
    }

    // 全局键盘流快捷键
    window.addEventListener("keydown", (e) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        openCmdPalette();
        return;
      }
      if (e.altKey && e.key.toLowerCase() === "b") {
        e.preventDefault();
        popover.classList.toggle("open");
        return;
      }
      if (e.key === "Escape") {
        cmdModal.classList.remove("show");
        addModal.classList.remove("show");
        settingsModal.classList.remove("show");
        ioModal.classList.remove("show");
        popover.classList.remove("open");
        return;
      }
      if (["INPUT", "TEXTAREA", "SELECT"].includes(document.activeElement.tagName)) return;

      if (e.code === "Space") {
        e.preventDefault();
        isFlipped = !isFlipped;
        renderFlashcard();
      } else if (e.key === "ArrowRight") {
        document.getElementById("nextCardBtn").click();
      } else if (e.key === "ArrowLeft") {
        document.getElementById("prevCardBtn").click();
      } else if (["1", "2", "3", "4"].includes(e.key)) {
        handleRateCard(Number(e.key));
      } else if (e.key.toLowerCase() === "v") {
        document.getElementById("speakWordBtn").click();
      } else if (e.key.toLowerCase() === "s") {
        document.getElementById("toggleStarBtn").click();
      }
    });

    setInterval(() => {
      tickerIndex++;
      renderCornerBubble();
    }, 10000);

    if (syncChannel) {
      syncChannel.onmessage = () => {
        appState = loadAppState();
        renderAll();
      };
    }
    window.addEventListener("storage", () => {
      appState = loadAppState();
      renderAll();
    });
  }

  populateGroupSelect();
  bindEvents();
  renderAll();
})();
