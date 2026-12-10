// 깃털 런처 화면
{
const CATALOG_URL = "https://knucdragon.github.io/featherx/catalog.json";
const T = window.__TAURI__;
const invoke = (cmd, args) => T ? T.core.invoke(cmd, args) : Promise.reject("Tauri 환경이 아님");

const st = { cat: null, progs: [], self: null, ins: {}, busy: null, prog: {}, filter: "all", appVer: "", checkedAt: null, opt: null, selfBusy: false };
const $ = s => document.querySelector(s);
const esc = s => String(s ?? "").replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
const mb = n => n ? (n / 1048576).toFixed(n >= 104857600 ? 0 : 1) + "MB" : "";

// 버전 비교: "0.11.7" > "0.4.2" 처럼 숫자 단위로
const cmp = (a, b) => {
  const pa = String(a).split(/[.\-]/).map(x => parseInt(x, 10) || 0), pb = String(b).split(/[.\-]/).map(x => parseInt(x, 10) || 0);
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) { const d = (pa[i] || 0) - (pb[i] || 0); if (d) return d > 0 ? 1 : -1; }
  return 0;
};
const latest = p => (p.versions || [])[0];
const status = p => {
  if (p.soon || !latest(p)) return "soon";
  const i = st.ins[p.id];
  if (!i || !i.installed) return "none";
  if (!i.version) return "unknown";
  return cmp(i.version, latest(p).version) < 0 ? "update" : "ok";
};
// 처음 올라온 지 14일 안 된 프로그램은 '새 프로그램' 표시
const day = s => { const m = String(s || "").match(/(\d{4})\D(\d{1,2})\D(\d{1,2})/); return m ? new Date(+m[1], +m[2] - 1, +m[3]) : null; };
const isNew = p => { const vs = p.versions || []; const d = vs.length && day(vs[vs.length - 1].date); return !!d && Date.now() - d < 14 * 864e5; };
const hm = t => new Date(t).toLocaleTimeString("ko-KR", { hour: "2-digit", minute: "2-digit" });
const notesOf = v => !v ? [] : Array.isArray(v.notes) ? v.notes.filter(Boolean) : v.notes ? [String(v.notes)] : [];
const SILENT = { silent: true };
// 프로그램 아이콘: 런처가 저장해 둔 그림(imgData) → 없으면 목록(catalog.json)의 img 를 목록 주소 기준으로 읽음 → 못 받으면 이모지
const iconSrc = p => { if (p.imgData) return p.imgData; try { return p.img ? new URL(p.img, CATALOG_URL).href : ""; } catch (_) { return ""; } };
const emoji = p => `<i class="tf">${esc(p?.icon || "🪶")}</i>`;
const iconHtml = p => iconSrc(p) ? `<div class="ic img"><img src="${esc(iconSrc(p))}" alt="" draggable="false"></div>` : `<div class="ic">${emoji(p)}</div>`;
const req = v => ({ version: v.version, type: v.type, args: v.args || [], sha256: v.sha256, drive: v.drive, size: v.size || null });

function toast(msg, err) {
  const t = document.createElement("div");
  t.className = "toast" + (err ? " err" : "");
  t.textContent = msg;
  document.body.appendChild(t);
  setTimeout(() => t.remove(), err ? 6000 : 3200);
}

// ───────── 불러오기 ─────────
function applyCat(c) {
  st.cat = c;
  st.progs = (c.programs || []).filter(p => !p.self);
  st.self = (c.programs || []).find(p => p.self) || null;
}
// 첫 화면을 다 그린 뒤 창을 보여 줌(빈 창이 먼저 뜨지 않게)
let shown = false;
async function ready() {
  if (shown) return;
  shown = true;
  try { await Promise.race([document.fonts.ready, new Promise(r => setTimeout(r, 200))]); } catch (_) {}
  // 화면이 없을 때 알림에서 고른 동작(모두 업데이트 등)이 있으면 이어서 함
  invoke("ui_ready").then(a => { if (a) onAction(a); }).catch(() => {});
}
// net=false: 런처가 뒤에서 방금 받아 저장한 목록만 다시 읽음(네트워크 없이)
async function load(net = true) {
  if (!st.appVer) { try { st.appVer = await invoke("app_version"); } catch (_) {} }
  // 1) 저장해 둔 목록으로 바로 그림
  if (!st.cat || !net) {
    try {
      const c = await invoke("cached_catalog");
      if (c) {
        applyCat(c);
        await scan();
        if (!net) { st.checkedAt = new Date(); $("#status").textContent = "목록 확인 " + hm(st.checkedAt); }
        else $("#status").textContent = "새 목록 확인 중…";
        render();
      }
    } catch (_) {}
  }
  ready();
  if (!net) return;
  // 2) 새 목록 확인
  $("#status").textContent = st.cat ? "새 목록 확인 중…" : "목록 확인 중…";
  try {
    applyCat(await invoke("fetch_catalog", { url: CATALOG_URL }));
    await scan();
    st.checkedAt = new Date();
    $("#status").textContent = "목록 확인 " + hm(st.checkedAt);
  } catch (e) {
    $("#status").textContent = st.cat ? "새 목록을 받지 못함 — 저장해 둔 목록 표시" : "목록을 받지 못함";
    if (!st.cat) $("#list").innerHTML = `<div class="empty"><i class="tf">⚠️</i>목록을 받지 못함 — 인터넷 연결 확인 뒤 ‘새로 고침’<br><small>${esc(e)}</small></div>`;
    toast(String(e), true);
  }
  render();
}
async function scan() {
  const programs = st.progs.filter(p => !p.soon).map(p => ({ id: p.id, detect: p.detect || null }));
  st.ins = await invoke("scan_installed", { programs });
}

// ───────── 그리기 ─────────
function row(p) {
  const s = status(p), i = st.ins[p.id] || {}, L = latest(p);
  const tags = [];
  if (s === "soon") tags.push(`<span class="tag upd">준비 중</span>`);
  else {
    if (!i.installed && isNew(p)) tags.push(`<span class="tag upd">새 프로그램</span>`);
    if (i.installed) tags.push(`<span class="tag cur">설치됨${i.version ? " v" + esc(i.version) : ""}</span>`);
    if (s === "update" || s === "none" || s === "unknown") tags.push(`<span class="tag ${s === "update" ? "upd" : "new"}">최신 v${esc(L.version)}</span>`);
    if (s === "ok") tags.push(`<span class="tag ok">최신 상태</span>`);
  }
  const busy = st.busy === p.id, locked = !!st.busy;
  let main = "";
  if (s === "none") main = `<button class="btn" data-a="install" ${locked ? "disabled" : ""}><i class="tf">⬇️</i>설치</button>`;
  else if (s === "update") main = `<button class="btn upd" data-a="install" ${locked ? "disabled" : ""}><i class="tf">🔄</i>업데이트</button>`;
  else if (s === "unknown") main = `<button class="btn ghost" data-a="install" ${locked ? "disabled" : ""}>최신으로 설치</button>`;
  else if (s === "ok") main = i.exe_path
    ? `<button class="btn" data-a="run" ${busy ? "disabled" : ""} title="최신 상태 — 바로 실행"><i class="tf">▶️</i>실행</button>`
    : `<button class="btn ghost" disabled><i class="tf">✅</i>최신</button>`;
  const more = s === "soon" ? "" : `<button class="more" data-a="more" aria-label="${esc(p.name)} 더 보기" ${locked ? "disabled" : ""}>⋯</button>`;
  const meta = L ? `${mb(L.size)} · ${esc(L.date || "")}` : "";
  return `<article class="row ${s === "soon" ? "soon" : ""} ${busy ? "busy" : ""}" data-id="${esc(p.id)}">
    ${iconHtml(p)}
    <div class="nm"><h3>${esc(p.name)}</h3>${tags.join("")}</div>
    <div class="act">${main}${more}</div>
    <div class="desc">${esc(p.desc || "")}${meta ? ` <span style="opacity:.8">· ${meta}</span>` : ""}</div>
    <ul class="feat">${(p.features || []).map(f => `<li>${esc(f)}</li>`).join("")}</ul>
    ${s === "update" && notesOf(L).length ? `<div class="notes"><i class="tf">📝</i><span><b>v${esc(L.version)}에서 바뀐 점</b> ${notesOf(L).map(esc).join(" · ")}</span></div>` : ""}
    <div class="prog"><div class="track"><div class="fill"></div></div><div class="prow"><div class="ptxt">준비 중…</div><button class="pcancel" data-a="cancel" hidden>받기 취소</button></div></div>
  </article>`;
}
function render() {
  const all = st.progs, ins = all.filter(p => st.ins[p.id]?.installed), upd = all.filter(p => status(p) === "update");
  $("#nAll").textContent = all.filter(p => !p.soon).length;
  $("#nIns").textContent = ins.length;
  $("#nUpd").textContent = upd.length;
  $("#updAll").hidden = upd.length === 0;
  $("#updN").textContent = upd.length;
  $("#updAll").disabled = !!st.busy;
  $("#refresh").disabled = !!st.busy;
  let list = st.filter === "installed" ? ins : st.filter === "update" ? upd : all;
  if (st.cat) {
    $("#list").innerHTML = list.length ? list.map(row).join("")
      : `<div class="empty"><i class="tf">${st.filter === "update" ? "✅" : "📦"}</i>${st.filter === "update" ? "모두 최신 상태" : "설치된 깃털x 프로그램 없음"}</div>`;
  }
  // 런처 자신의 업데이트
  const sl = st.self && latest(st.self);
  const selfNew = sl && st.appVer && cmp(sl.version, st.appVer) > 0;
  $("#selfBanner").hidden = !selfNew;
  if (selfNew) {
    const n = notesOf(sl);
    $("#selfText").textContent = `깃털 런처 새 버전 v${sl.version} — 지금 v${st.appVer} · 업데이트하면 설치 뒤 자동으로 다시 켜짐${n.length ? " · 바뀐 점: " + n.slice(0, 3).join(", ") : ""}`;
  }
  $("#selfBtn").disabled = st.selfBusy || !!st.busy;
  $("#ver").textContent = st.appVer ? `깃털 런처 v${st.appVer}` : "";
  $("#watch").innerHTML = st.opt ? (st.opt.notify ? `<i class="tf">🔔</i> 1시간마다 새 버전 확인·알림` : "새 버전 알림 꺼짐") : "";
  $("#catDate").textContent = st.cat?.updated ? `목록 갱신 ${st.cat.updated}` : "";
  if (st.busy) paintProgress(st.busy);
}
function paintProgress(id) {
  const r = document.querySelector(`.row[data-id="${CSS.escape(id)}"]`);
  if (!r) return;
  r.classList.add("busy");
  const p = st.prog[id] || { phase: "download", received: 0, total: 0 };
  const fill = r.querySelector(".fill"), txt = r.querySelector(".ptxt"), cancel = r.querySelector(".pcancel");
  if (cancel) cancel.hidden = p.phase !== "download";
  if (p.phase === "download" && p.total) {
    fill.classList.remove("ind");
    fill.style.width = Math.min(100, p.received / p.total * 100).toFixed(1) + "%";
    txt.textContent = `내려받는 중 ${mb(p.received)} / ${mb(p.total)}`;
  } else {
    fill.classList.add("ind");
    fill.style.width = "";
    txt.textContent = { download: "내려받는 중…", install: "설치 중… 진행 창이 닫힐 때까지 기다리기", uninstall: "제거 중…", done: "마무리 중…", close: "프로그램 닫는 중…" }[p.phase] || "작업 중…";
  }
}

// ───────── 작업 ─────────
async function job(id, fn) {
  if (st.busy) return;
  st.busy = id; st.prog[id] = { phase: "download", received: 0, total: 0 };
  render();
  try { await fn(); }
  catch (e) { if (e !== SILENT) { const m = String(e).replace(/^DRIVE:/, ""); toast(m, m !== "내려받기를 취소함"); } }
  finally {
    st.busy = null; delete st.prog[id];
    try { await scan(); } catch (_) {}
    render();
  }
}
const byId = id => st.progs.find(p => p.id === id);

async function doInstall(p, v) {
  try { await invoke("install", { id: p.id, ver: req(v) }); }
  catch (e) {
    const m = String(e);
    if (m.startsWith("DRIVE:")) { driveFail(p, v, m.slice(6)); throw SILENT; }
    throw m;
  }
  toast(`${p.name} v${v.version} 설치 완료`);
}
// 드라이브에서 못 받았을 때: 다시 시도 또는 드라이브에서 직접 받기
function driveFail(p, v, msg) {
  setTimeout(() => {
    const s = dialog(`<h2>${esc(p.name)} 설치 파일을 받지 못함</h2><p>${esc(msg)}</p>
      <div class="dnote">드라이브에서 직접 받아 실행해도 됨 — 설치가 끝나면 런처가 자동으로 인식함</div>
      <div class="dact"><button class="btn ghost" data-close>닫기</button><button class="btn ghost" data-retry>다시 시도</button><button class="btn" data-drive>드라이브에서 직접 받기</button></div>`);
    s.querySelector("[data-retry]").addEventListener("click", () => { s.remove(); install(p, v); });
    s.querySelector("[data-drive]").addEventListener("click", () => { s.remove(); invoke("open_external", { url: `https://drive.google.com/file/d/${v.drive}/view` }).catch(e => toast(String(e), true)); });
  }, 50);
}
// 켜져 있는 프로그램은 닫은 뒤 진행. 진행할 목록을 돌려주고, 취소하면 null
async function ensureClosed(list) {
  const running = [];
  for (const p of list) {
    if (!st.ins[p.id]?.installed) continue;
    try { if (await invoke("is_running", { detect: p.detect || null })) running.push(p); } catch (_) {}
  }
  if (!running.length) return list;
  return new Promise(resolve => {
    let done = false;
    const fin = v => { if (!done) { done = true; s.remove(); resolve(v); } };
    const names = running.map(p => p.name).join(", ");
    const rest = list.filter(p => !running.includes(p));
    const s = dialog(`<h2>켜져 있는 프로그램</h2><p><b>${esc(names)}</b> — 켜져 있어 닫아야 업데이트할 수 있음. 저장하지 않은 작업이 있으면 먼저 저장.</p>
      <div class="dact"><button class="btn ghost" data-close>취소</button>${rest.length ? `<button class="btn ghost" data-skip>켜진 것 빼고 진행</button>` : ""}<button class="btn upd" data-ok>닫고 계속</button></div>`);
    s.addEventListener("click", e => { if (e.target === s || e.target.closest("[data-close]")) fin(null); });
    s.querySelector("[data-skip]")?.addEventListener("click", () => fin(rest));
    s.querySelector("[data-ok]").addEventListener("click", async ev => {
      ev.target.disabled = true; ev.target.textContent = "닫는 중…";
      const stuck = [];
      for (const p of running) {
        let ok = false;
        try { ok = await invoke("close_program", { id: p.id, detect: p.detect || null, force: false }); } catch (_) {}
        if (!ok) stuck.push(p);
      }
      if (!stuck.length) return fin(list);
      s.querySelector(".dlg").innerHTML = `<h2>닫히지 않은 프로그램</h2><p><b>${esc(stuck.map(p => p.name).join(", "))}</b> — 저장 여부를 묻는 창이 떠 있을 수 있음. 직접 닫고 ‘다시 확인’을 누르거나 강제로 닫기(저장하지 않은 내용은 사라짐).</p>
        <div class="dact"><button class="btn ghost" data-close>취소</button><button class="btn ghost" data-retry>다시 확인</button><button class="btn upd" data-force>강제로 닫고 계속</button></div>`;
      s.querySelector("[data-retry]").addEventListener("click", async () => {
        const still = [];
        for (const p of stuck) { try { if (await invoke("is_running", { detect: p.detect || null })) still.push(p); } catch (_) {} }
        if (still.length) toast(`아직 켜져 있음: ${still.map(p => p.name).join(", ")}`, true); else fin(list);
      });
      s.querySelector("[data-force]").addEventListener("click", async () => {
        for (const p of stuck) { try { await invoke("close_program", { id: p.id, detect: p.detect || null, force: true }); } catch (_) {} }
        fin(list);
      });
    });
  });
}
async function run(p) {
  try { await invoke("launch", { id: p.id, detect: p.detect || null }); toast(`${p.name} 실행`); }
  catch (e) { toast(String(e), true); }
}
async function doUninstall(p) {
  const i = st.ins[p.id];
  if (!i?.uninstall && !i?.quiet_uninstall) throw "제거 명령을 찾지 못함 — 윈도 설정 > 앱에서 직접 제거";
  await invoke("uninstall", { id: p.id, uninstall: i.uninstall || "", quiet: i.quiet_uninstall || null, kind: latest(p)?.type || null });
}

async function install(p, v) {
  if (st.busy) return;
  const go = await ensureClosed([p]);
  if (!go || !go.length) return;
  job(p.id, async () => {
    const i = st.ins[p.id];
    // 낮은 버전으로 되돌릴 때는 지금 버전을 먼저 지움
    if (i?.installed && i.version && cmp(v.version, i.version) < 0) {
      st.prog[p.id] = { phase: "uninstall" }; paintProgress(p.id);
      await doUninstall(p);
    }
    await doInstall(p, v);
  });
}
async function updateAll() {
  if (st.busy) return;
  const list = await ensureClosed(st.progs.filter(p => status(p) === "update"));
  if (!list) return;
  for (const p of list) {
    await job(p.id, () => doInstall(p, latest(p)));
  }
}

// ───────── 차림표·대화상자 ─────────
function closeMenu() { document.querySelectorAll(".menu,.scrim").forEach(m => m.remove()); }
function openMenu(p, anchor) {
  closeMenu();
  const i = st.ins[p.id] || {};
  const m = document.createElement("div");
  m.className = "menu";
  m.innerHTML = `<button data-m="run" ${i.exe_path ? "" : "disabled"}><i class="tf">▶️</i>실행</button>
    <button data-m="vers"><i class="tf">⏪</i>이전 버전 설치</button>
    <button data-m="reinstall" ${i.installed ? "" : "disabled"}><i class="tf">🔁</i>최신 버전 다시 설치</button>
    <button data-m="remove" ${i.installed ? "" : "disabled"}><i class="tf">🗑️</i>제거</button>`;
  document.body.appendChild(m);
  const r = anchor.getBoundingClientRect();
  m.style.top = Math.min(r.bottom + 6, innerHeight - m.offsetHeight - 10) + "px";
  m.style.left = Math.max(10, r.right - m.offsetWidth) + "px";
  m.addEventListener("click", e => {
    const b = e.target.closest("button[data-m]"); if (!b || b.disabled) return;
    closeMenu();
    if (b.dataset.m === "run") run(p);
    if (b.dataset.m === "vers") versions(p);
    if (b.dataset.m === "reinstall") install(p, latest(p));
    if (b.dataset.m === "remove") confirmRemove(p);
  });
}
function dialog(html) {
  closeMenu();
  const s = document.createElement("div");
  s.className = "scrim";
  s.innerHTML = `<div class="dlg" role="dialog" aria-modal="true">${html}</div>`;
  s.addEventListener("click", e => { if (e.target === s || e.target.closest("[data-close]")) s.remove(); });
  document.body.appendChild(s);
  return s;
}
function versions(p) {
  const i = st.ins[p.id] || {};
  const rows = (p.versions || []).map((v, k) => {
    const cur = i.version && cmp(i.version, v.version) === 0;
    return `<div class="vrow"><b>v${esc(v.version)}</b>${k === 0 ? '<span class="tag new">최신</span>' : ""}${cur ? '<span class="tag cur">설치됨</span>' : ""}<span>${esc(v.date || "")} · ${mb(v.size)}</span><span class="sp"></span>
      <button class="btn ghost" data-v="${k}" ${cur ? "disabled" : ""}>이 버전 설치</button>${notesOf(v).length ? `<div class="vnote">${notesOf(v).map(esc).join(" · ")}</div>` : ""}</div>`;
  }).join("");
  const s = dialog(`<h2>${esc(p.name)} 버전 고르기</h2>
    <p>${i.installed ? `지금 설치된 버전${i.version ? " v" + esc(i.version) : ""}보다 낮은 버전을 고르면 먼저 제거한 뒤 설치함.` : "원하는 버전을 골라 설치."}</p>
    <div class="vlist">${rows}</div><div class="dact"><button class="btn ghost" data-close>닫기</button></div>`);
  s.addEventListener("click", e => {
    const b = e.target.closest("button[data-v]"); if (!b || b.disabled) return;
    s.remove(); install(p, p.versions[+b.dataset.v]);
  });
}
function confirmRemove(p) {
  const s = dialog(`<h2>${esc(p.name)} 제거</h2><p>설치된 프로그램을 지움. 언제든 깃털 런처에서 다시 설치할 수 있음.</p>
    <div class="dact"><button class="btn ghost" data-close>취소</button><button class="btn upd" data-ok>제거</button></div>`);
  s.querySelector("[data-ok]").addEventListener("click", async () => {
    s.remove();
    const go = await ensureClosed([p]);
    if (!go || !go.length) return;
    job(p.id, () => doUninstall(p).then(() => toast(`${p.name} 제거 완료`)));
  });
}

// ───────── 이벤트 ─────────
$("#list").addEventListener("click", e => {
  const b = e.target.closest("button[data-a]"); if (!b || b.disabled) return;
  if (b.dataset.a === "cancel") { b.disabled = true; invoke("cancel_download").catch(() => {}); return; }
  const p = byId(b.closest(".row").dataset.id); if (!p) return;
  if (b.dataset.a === "run") run(p);
  if (b.dataset.a === "install") install(p, latest(p));
  if (b.dataset.a === "more") openMenu(p, b);
});
document.querySelectorAll(".chip").forEach(c => c.addEventListener("click", () => {
  st.filter = c.dataset.f;
  document.querySelectorAll(".chip").forEach(x => x.setAttribute("aria-pressed", x === c));
  render();
}));
$("#refresh").addEventListener("click", () => { if (!st.busy) load(); });
$("#updAll").addEventListener("click", () => { if (!st.busy) updateAll(); });
async function selfUpdate() {
  const v = st.self && latest(st.self);
  if (!v || st.busy || st.selfBusy) return;
  if (!(st.appVer && cmp(v.version, st.appVer) > 0)) { toast("깃털 런처가 이미 최신 상태임"); return; }
  st.selfBusy = true; render();
  $("#selfBtn").textContent = "받는 중…";
  const off = T ? await T.event.listen("fl-progress", ev => {
    const p = ev.payload; if (p.id !== "feather-launcher") return;
    $("#selfBtn").textContent = p.phase === "install" ? "설치 중… 곧 다시 켜짐" : p.total ? `받는 중 ${Math.round(p.received / p.total * 100)}%` : "받는 중…";
  }) : null;
  try { await invoke("self_update", { ver: req(v) }); }
  catch (e) { toast(String(e).replace(/^DRIVE:/, ""), true); st.selfBusy = false; $("#selfBtn").textContent = "지금 업데이트"; render(); }
  finally { if (off) off(); }
}
$("#selfBtn").addEventListener("click", selfUpdate);

// ───────── 설정(자동 실행·알림) ─────────
async function loadOpt() {
  try {
    st.opt = await invoke("get_settings");
    if (st.opt.updated_from) { toast(`깃털 런처 v${st.opt.updated_from} → v${st.appVer || ""} 업데이트 완료`); st.opt.updated_from = null; }
  } catch (_) {}
  render();
}
function openSettings() {
  const o = st.opt || { autostart: true, notify: true, auto_self: true, last_check: 0 };
  const s = dialog(`<h2>깃털 런처 설정</h2>
    <label class="opt"><input type="checkbox" class="sw" id="optAuto" ${o.autostart ? "checked" : ""}><span><b>윈도 시작할 때 켜기</b><small>알림 영역에서 조용히 실행 — 새 버전 알림을 받으려면 켜 두기</small></span></label>
    <label class="opt"><input type="checkbox" class="sw" id="optNotify" ${o.notify ? "checked" : ""}><span><b>새 버전 알림 받기</b><small>1시간마다 목록을 확인해 설치한 프로그램의 새 버전, 새로 올라온 프로그램, 깃털 런처 새 버전을 윈도 알림으로 알려 줌(같은 내용은 하루 한 번)</small></span></label>
    <label class="opt"><input type="checkbox" class="sw" id="optSelf" ${o.auto_self ? "checked" : ""}><span><b>깃털 런처 자동 업데이트</b><small>런처 새 버전이 나오면 창을 안 보고 있을 때 알아서 설치하고 다시 켬(다른 프로그램은 알림만 하고 직접 업데이트)</small></span></label>
    <div class="dnote">창을 닫아도 알림 영역(작업 표시줄 오른쪽)에서 계속 실행됨 · 완전히 끄려면 깃털 아이콘 오른쪽 클릭 > 깃털 런처 종료${o.last_check ? `<br>마지막 확인 ${hm(o.last_check * 1000)}` : ""}</div>
    <div class="dact"><button class="btn ghost" data-log><i class="tf">📂</i>작업 기록</button><span class="sp"></span><button class="btn ghost" data-check>지금 확인</button><button class="btn" data-close>닫기</button></div>`);
  const set = async (key, el) => {
    try { st.opt = await invoke("set_option", { key, on: el.checked }); render(); }
    catch (e) { el.checked = !el.checked; toast(String(e), true); }
  };
  s.querySelector("#optAuto").addEventListener("change", e => set("autostart", e.target));
  s.querySelector("#optNotify").addEventListener("change", e => set("notify", e.target));
  s.querySelector("#optSelf").addEventListener("change", e => set("auto_self", e.target));
  s.querySelector("[data-log]").addEventListener("click", () => invoke("open_log_dir").catch(err => toast(String(err), true)));
  s.querySelector("[data-check]").addEventListener("click", async e => {
    e.target.disabled = true; e.target.textContent = "확인 중…";
    try { await invoke("check_now"); await loadOpt(); await load(false); toast("새 버전 확인 완료"); }
    catch (err) { toast(String(err), true); }
    s.remove();
  });
}
$("#settings").addEventListener("click", openSettings);

// 알림·알림 영역 메뉴에서 고른 동작
async function onAction(a) {
  if (st.busy || st.selfBusy) return;
  if (!st.cat || !st.checkedAt || Date.now() - st.checkedAt > 60000) await load();
  if (a === "update-all") updateAll();
  if (a === "self-update") selfUpdate();
}
// 아이콘 그림을 못 받으면 이모지로 바꿈
document.addEventListener("error", e => {
  const im = e.target, ic = im && im.tagName === "IMG" && im.closest(".ic");
  if (!ic) return;
  ic.classList.remove("img");
  ic.innerHTML = emoji(byId(ic.closest(".row")?.dataset.id));
}, true);
document.addEventListener("click", e => { if (!e.target.closest(".menu,.more")) document.querySelectorAll(".menu").forEach(m => m.remove()); });
document.addEventListener("keydown", e => {
  if (e.key === "F5") { e.preventDefault(); if (!st.busy) load(); }
  if (e.key === "Escape") closeMenu();
});
if (T) {
  T.event.listen("fl-progress", ev => { const p = ev.payload; st.prog[p.id] = p; if (st.busy === p.id) paintProgress(p.id); });
  // 뒤에서 확인한 결과가 오면 방금 저장한 목록으로 다시 그림(네트워크로 또 받지 않음)
  T.event.listen("fl-check", () => { if (!st.busy && !st.selfBusy) { load(false); loadOpt(); } });
  T.event.listen("fl-settings", () => loadOpt());
  T.event.listen("fl-action", ev => onAction(ev.payload));
}
// 창을 다시 볼 때 30분이 지났으면 목록 다시 확인
document.addEventListener("visibilitychange", () => { if (!document.hidden && !st.busy && st.checkedAt && Date.now() - st.checkedAt > 1800000) load(); });

load().then(loadOpt);
}
