'use strict';
const T = window.__TAURI__;
const invoke = T.core.invoke;
const listen = T.event.listen;
const $ = (s) => document.querySelector(s);
const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };

const st = { settings: null, chats: [], chat: null, running: new Set(), cmds: [], models: [], live: null, pulls: {}, permQueue: [] };

/* ---------------- markdown (tiny, safe: builds from escaped text) ---------------- */
const esc = (s) => s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
function md(src) {
  const parts = src.split(/```/);
  return parts.map((p, i) => {
    if (i % 2) { const nl = p.indexOf('\n'); return '<pre><code>' + esc(nl >= 0 ? p.slice(nl + 1) : p) + '</code></pre>'; }
    return esc(p).split(/\n{2,}/).filter((x) => x.trim()).map((para) => '<p>' + para
      .replace(/`([^`\n]+)`/g, '<code>$1</code>')
      .replace(/\*\*([^*\n]+)\*\*/g, '<b>$1</b>')
      .replace(/^#{1,6} (.*)$/gm, '<b>$1</b>')
      .replace(/\n/g, '<br>') + '</p>').join('');
  }).join('');
}

/* ---------------- rendering ---------------- */
const msgs = $('#messages');
const nearBottom = () => msgs.scrollHeight - msgs.scrollTop - msgs.clientHeight < 120;
const scroll = (force) => { if (force || nearBottom()) msgs.scrollTop = msgs.scrollHeight; };

function toolCard(name, args, state) {
  const d = el('details', 'tool');
  const s = el('summary');
  s.append(el('span', 'dot ' + state), el('span', null, name));
  const a = args && (args.command || args.path || args.query || args.url) || (args ? JSON.stringify(args) : '');
  s.append(el('b', null, a));
  d.append(s);
  d.result = el('pre'); d.append(d.result);
  return d;
}
function setToolResult(card, text) {
  card.result.textContent = text;
  const dot = card.querySelector('.dot');
  dot.className = 'dot ' + (/^Error/.test(text) ? 'err' : 'ok');
}

function renderChat() {
  const c = st.chat;
  msgs.replaceChildren();
  st.live = null;
  if (!c) { msgs.append(emptyState()); return; }
  $('#chatTitle').value = c.title || 'Neuer Chat';
  const pending = [];
  for (const m of c.messages) {
    if (m.role === 'user') msgs.append(el('div', 'msg-user', m.content));
    else if (m.role === 'assistant') {
      if (m.content) { const d = el('div', 'msg-ai'); d.innerHTML = md(m.content); msgs.append(d); }
      for (const tc of m.tool_calls || []) { const card = toolCard(tc.function.name, tc.function.arguments, 'ok'); pending.push(card); msgs.append(card); }
    } else if (m.role === 'tool') { const card = pending.shift(); if (card) setToolResult(card, m.content); }
  }
  if (!c.messages.length) msgs.append(emptyState());
  syncBar();
  scroll(true);
}
function emptyState() {
  const d = el('div', 'empty');
  d.append(el('h2', null, 'Was soll Lama Code tun?'));
  d.append(el('div', null, st.settings && st.settings.workspaces.length ? 'Wähle oben Ordner und Modell, dann schreib los.' : 'Füge zuerst unter Einstellungen einen Arbeitsordner hinzu.'));
  return d;
}

function syncBar() {
  const c = st.chat; if (!c) return;
  const ws = $('#wsSelect'); ws.replaceChildren();
  if (!c.workspace) ws.append(new Option('Kein Ordner', ''));
  for (const w of st.settings.workspaces) ws.append(new Option(w.split(/[\\/]/).filter(Boolean).pop() || w, w));
  ws.value = c.workspace || '';
  ws.title = c.workspace || '';
  const ms = $('#modelSelect'); ms.replaceChildren();
  if (!c.model) ms.append(new Option('Modell wählen', ''));
  const names = st.models.map((m) => m.name);
  if (c.model && !names.includes(c.model)) names.unshift(c.model);
  for (const n of names) ms.append(new Option(n, n));
  ms.value = c.model || '';
  const run = st.running.has(c.id);
  $('#sendBtn').hidden = run; $('#stopBtn').hidden = !run;
}

function renderChatList() {
  const q = $('#chatSearch').value.toLowerCase();
  const list = $('#chatList'); list.replaceChildren();
  const day = 864e5, now = Date.now();
  let group = '';
  for (const c of st.chats) {
    if (q && !(c.title || '').toLowerCase().includes(q)) continue;
    const g = now - c.updated < day ? 'Heute' : now - c.updated < 7 * day ? 'Letzte 7 Tage' : 'Älter';
    if (g !== group) { list.append(el('div', 'group', g)); group = g; }
    const b = el('button', 'chat-item' + (st.chat && st.chat.id === c.id ? ' active' : ''));
    b.append(el('span', null, c.title || 'Neuer Chat'));
    const del = el('span', 'del', '×'); del.title = 'Löschen'; del.setAttribute('role', 'button'); del.setAttribute('aria-label', 'Chat löschen');
    del.onclick = async (e) => { e.stopPropagation(); if (!confirm('Chat löschen?')) return; await invoke('delete_chat', { id: c.id }); if (st.chat && st.chat.id === c.id) st.chat = null; await refreshChats(); renderChat(); };
    b.append(del);
    b.onclick = () => openChat(c.id);
    list.append(b);
  }
}

/* ---------------- live streaming (batched per frame) ---------------- */
let buf = '', thinkBuf = '', frame = 0;
function flush() {
  frame = 0;
  if (!st.live) return;
  const stick = nearBottom();
  if (thinkBuf) { if (!st.live.think) { st.live.think = el('div', 'thinking'); st.live.box.before(st.live.think); } st.live.think.textContent += thinkBuf; thinkBuf = ''; }
  if (buf) { st.live.text += buf; buf = ''; st.live.box.innerHTML = md(st.live.text); }
  if (stick) scroll(true);
}
function liveBox() {
  if (!st.live) { const box = el('div', 'msg-ai'); msgs.append(box); st.live = { box, text: '', think: null, cards: [] }; }
  return st.live;
}
function endLive() { flush(); st.live = null; }

listen('agent', (e) => {
  const p = e.payload;
  if (p.kind === 'permission') { st.permQueue.push(p); showPerm(); return; }
  if (p.kind === 'done') { st.running.delete(p.chat); refreshChats(); if (st.chat && st.chat.id === p.chat) openChat(p.chat); return; }
  if (!st.chat || p.chat !== st.chat.id) return;
  if (p.kind === 'token') { liveBox(); buf += p.text; if (!frame) frame = requestAnimationFrame(flush); }
  else if (p.kind === 'thinking') { liveBox(); thinkBuf += p.text; if (!frame) frame = requestAnimationFrame(flush); }
  else if (p.kind === 'tool_start') { endLive(); const card = toolCard(p.name, p.args, 'run'); msgs.append(card); (st.cards ||= []).push(card); scroll(); }
  else if (p.kind === 'tool_end') { const card = (st.cards || []).shift(); if (card) setToolResult(card, p.result); }
  else if (p.kind === 'info') { endLive(); msgs.append(el('div', 'info', p.message)); scroll(); }
  else if (p.kind === 'error') { endLive(); msgs.append(el('div', 'error', p.message)); scroll(); }
  else if (p.kind === 'usage') $('#ctx').textContent = 'Kontext ' + Math.round(100 * p.used / p.max) + '%';
});

/* ---------------- permission dialog ---------------- */
const perm = $('#perm');
function showPerm() {
  if (perm.open || !st.permQueue.length) return;
  const p = st.permQueue[0];
  const chat = st.chats.find((c) => c.id === p.chat);
  $('#permTitle').textContent = (p.danger ? 'Gefährlich: ' : '') + p.title + (chat && (!st.chat || st.chat.id !== p.chat) ? ' — ' + chat.title : '');
  $('#permDetail').textContent = p.detail;
  $('#permChat').hidden = !p.allow_chat;
  perm.classList.toggle('danger', !!p.danger);
  perm.returnValue = 'deny';
  perm.showModal();
  perm.querySelector(p.danger ? 'button[value=deny]' : 'button[value=once]').focus();
}
perm.addEventListener('close', async () => {
  const p = st.permQueue.shift();
  if (p) await invoke('permission_reply', { id: p.id, decision: perm.returnValue || 'deny' });
  showPerm();
});

/* ---------------- chat actions ---------------- */
async function refreshChats() { st.chats = await invoke('list_chats'); renderChatList(); }
async function openChat(id) {
  show('chat');
  st.chat = await invoke('load_chat', { id });
  st.cards = [];
  renderChat(); renderChatList();
}
async function newChat() {
  const c = await invoke('new_chat', { workspace: st.chat && st.chat.workspace || null });
  await refreshChats();
  await openChat(c.id);
  $('#input').focus();
}
async function send() {
  const input = $('#input');
  const text = input.value.trim();
  if (!text) return;
  if (!st.chat) await newChat();
  if (st.running.has(st.chat.id)) return;
  input.value = ''; hideSlash(); autosize();
  const empty = msgs.querySelector('.empty'); if (empty) empty.remove();
  if (!text.startsWith('/')) msgs.append(el('div', 'msg-user', text));
  st.running.add(st.chat.id); st.cards = []; syncBar(); scroll(true);
  try { await invoke('send_message', { chat: st.chat.id, text }); }
  catch (e) { st.running.delete(st.chat.id); msgs.append(el('div', 'error', String(e))); syncBar(); }
}

$('#sendBtn').onclick = send;
$('#stopBtn').onclick = () => st.chat && invoke('stop', { chat: st.chat.id });
$('#newChat').onclick = newChat;
$('#chatSearch').oninput = renderChatList;
$('#chatTitle').onchange = async (e) => { if (!st.chat) return; st.chat = await invoke('update_chat', { id: st.chat.id, title: e.target.value }); refreshChats(); };
$('#modelSelect').onchange = async (e) => {
  if (!st.chat || !e.target.value) return;
  try { st.chat = await invoke('update_chat', { id: st.chat.id, model: e.target.value }); } catch (err) { alert(err); }
  st.settings.model = e.target.value; await invoke('save_settings', { settings: st.settings });
};
$('#wsSelect').onchange = async (e) => {
  if (!st.chat || !e.target.value) return;
  try { st.chat = await invoke('update_chat', { id: st.chat.id, workspace: e.target.value }); syncBar(); } catch (err) { alert(err); }
};

/* ---------------- composer + slash menu ---------------- */
const input = $('#input'), slash = $('#slashMenu');
let slashSel = 0, slashItems = [];
function autosize() { input.style.height = 'auto'; input.style.height = Math.min(input.scrollHeight, 240) + 'px'; }
function hideSlash() { slash.hidden = true; slashItems = []; }
function updateSlash() {
  const v = input.value;
  if (!v.startsWith('/') || /\s/.test(v)) return hideSlash();
  const q = v.slice(1).toLowerCase();
  slashItems = st.cmds.filter((c) => c.name.toLowerCase().includes(q)).slice(0, 40);
  if (!slashItems.length) return hideSlash();
  slashSel = Math.min(slashSel, slashItems.length - 1);
  slash.replaceChildren(...slashItems.map((c, i) => {
    const b = el('button', i === slashSel ? 'sel' : '');
    b.type = 'button';
    b.append(el('span', 'n', '/' + c.name), el('span', 'd', c.description));
    b.onmousedown = (e) => { e.preventDefault(); pickSlash(i); };
    return b;
  }));
  slash.hidden = false;
}
function pickSlash(i) { input.value = '/' + slashItems[i].name + ' '; hideSlash(); input.focus(); }
input.addEventListener('input', () => { autosize(); slashSel = 0; updateSlash(); });
input.addEventListener('keydown', (e) => {
  if (!slash.hidden) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); slashSel = (slashSel + (e.key === 'ArrowDown' ? 1 : -1) + slashItems.length) % slashItems.length; updateSlash(); return; }
    if (e.key === 'Tab') { e.preventDefault(); pickSlash(slashSel); return; }
    if (e.key === 'Escape') { hideSlash(); return; }
  }
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(); }
});
document.addEventListener('keydown', (e) => { if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'n') { e.preventDefault(); newChat(); } });

/* ---------------- views ---------------- */
function show(view) {
  for (const v of ['chat', 'models', 'plugins', 'settings']) $('#view-' + v).hidden = v !== view;
  document.querySelectorAll('.nav').forEach((n) => n.classList.toggle('active', n.dataset.view === view));
  if (view === 'models') loadModelsView();
  if (view === 'plugins') loadPlugins();
  if (view === 'settings') loadSettingsView();
}
document.querySelectorAll('.nav').forEach((n) => (n.onclick = () => show(n.dataset.view)));

/* ---------------- models ---------------- */
const fmtSize = (b) => (b / 1e9).toFixed(1) + ' GB';
async function refreshModels() {
  try { st.models = (await invoke('models')).models || []; } catch (e) { st.models = []; return String(e); }
  st.models.sort((a, b) => a.name.localeCompare(b.name));
}
async function loadModelsView() {
  const err = await refreshModels();
  const box = $('#installed'); box.replaceChildren();
  if (err) { box.append(el('div', 'item error', err)); }
  else if (!st.models.length) box.append(el('div', 'item muted', 'Noch keine Modelle installiert. Such unten eins aus (z. B. qwen3).'));
  for (const m of st.models) {
    const it = el('div', 'item');
    it.append(el('span', 'name grow', m.name), el('span', 'desc', (m.details && m.details.parameter_size || '') + ' · ' + fmtSize(m.size)));
    const del = el('button', 'btn ghost danger', 'Löschen');
    del.onclick = async () => { if (confirm(m.name + ' löschen?')) { await invoke('delete_model', { name: m.name }).catch(alert); loadModelsView(); } };
    it.append(del); box.append(it);
  }
  if (!$('#library').children.length) searchLib();
}
let libTimer;
$('#libSearch').oninput = () => { clearTimeout(libTimer); libTimer = setTimeout(searchLib, 300); };
async function searchLib() {
  const box = $('#library');
  box.replaceChildren(el('div', 'item muted', 'Lade…'));
  let list;
  try { list = await invoke('library', { q: $('#libSearch').value.trim() }); }
  catch (e) { box.replaceChildren(el('div', 'item error', 'Bibliothek nicht erreichbar: ' + e)); return; }
  box.replaceChildren();
  if (!list.length) box.append(el('div', 'item muted', 'Keine Treffer.'));
  const installed = new Set(st.models.map((m) => m.name));
  for (const m of list) {
    const it = el('div', 'item');
    const info = el('div', 'grow');
    const head = el('div'); head.append(el('span', 'name', m.name), el('span', 'desc', '  ' + (m.downloads ? m.downloads + ' Downloads' : '')));
    info.append(head, el('div', 'desc', m.description));
    const tags = el('div');
    for (const c of m.capabilities) tags.append(el('span', 'tag cap', c));
    info.append(tags);
    const acts = el('div', 'row');
    const variants = m.sizes.length ? m.sizes : ['latest'];
    for (const s of variants) {
      const name = m.name + ':' + s;
      const b = el('button', 'btn' + (installed.has(name) ? ' primary' : ''), (installed.has(name) ? '✓ ' : '↓ ') + s);
      b.title = installed.has(name) ? 'Installiert' : name + ' installieren';
      b.disabled = installed.has(name);
      b.onclick = () => pull(name, it);
      acts.append(b);
    }
    it.append(info, acts);
    box.append(it);
  }
}
async function pull(name, item) {
  let bar = item.querySelector('.progress');
  if (!bar) { const wrap = el('div', 'row'); bar = el('div', 'progress'); bar.append(el('i')); const lab = el('span', 'desc pull-label', name); wrap.append(bar, lab); item.append(wrap); }
  st.pulls[name] = { bar, label: item.querySelector('.pull-label') };
  try { await invoke('pull_model', { name }); st.pulls[name].label.textContent = name + ' installiert'; }
  catch (e) { st.pulls[name].label.textContent = 'Fehler: ' + e; }
  delete st.pulls[name];
  loadModelsView();
}
listen('pull', (e) => {
  const p = e.payload, ui = st.pulls[p.name]; if (!ui) return;
  if (p.total) ui.bar.firstChild.style.width = Math.round(100 * (p.completed || 0) / p.total) + '%';
  ui.label.textContent = p.name + ' · ' + (p.status || '') + (p.total ? ' ' + Math.round(100 * (p.completed || 0) / p.total) + '%' : '');
});

/* ---------------- plugins ---------------- */
async function loadPlugins(reload) {
  $('#mcpPath').textContent = await invoke('config_dir');
  const box = $('#mcpList'); box.replaceChildren(el('div', 'item muted', reload ? 'Verbinde…' : 'Lade…'));
  const status = await invoke(reload ? 'reload_plugins' : 'mcp_status');
  st.cmds = await invoke('slash_commands');
  box.replaceChildren();
  if (!status.length) box.append(el('div', 'item muted', 'Keine MCP-Server gefunden. Server aus Claude Code (~/.claude.json, Plugins) erscheinen hier automatisch.'));
  for (const s of status) {
    const it = el('div', 'item');
    it.append(el('span', 'dot ' + (s.ok ? 'ok' : 'err')));
    const info = el('div', 'grow');
    info.append(el('div', 'name', s.name), el('div', 'desc', s.source + ' · ' + (s.ok ? s.tools.length + ' Tools' : s.error)));
    it.append(info); box.append(it);
  }
  const cb = $('#cmdList'); cb.replaceChildren();
  for (const c of st.cmds) {
    const it = el('div', 'item');
    const info = el('div', 'grow'); info.append(el('div', 'name', '/' + c.name), el('div', 'desc', c.description));
    it.append(info, el('span', 'tag', c.kind)); cb.append(it);
  }
}
$('#reloadPlugins').onclick = () => loadPlugins(true);
listen('plugins-loaded', async () => { st.cmds = await invoke('slash_commands'); if (!$('#view-plugins').hidden) loadPlugins(); });

/* ---------------- settings ---------------- */
async function saveSettings() { await invoke('save_settings', { settings: st.settings }); applyTheme(); }
function applyTheme() {
  document.body.className = 'theme-' + st.settings.theme + (/Linux/.test(navigator.userAgent) ? ' no-vibrancy' : '');
  document.querySelectorAll('.theme-card').forEach((c) => c.classList.toggle('active', c.dataset.theme === st.settings.theme));
}
function loadSettingsView() {
  const s = st.settings;
  applyTheme();
  $('#setAuto').checked = s.autocompact; $('#setCtx').value = s.num_ctx; $('#setSteps').value = s.max_steps; $('#setUrl').value = s.ollama_url;
  const box = $('#wsList'); box.replaceChildren();
  if (!s.workspaces.length) box.append(el('div', 'item muted', 'Noch kein Ordner freigegeben.'));
  s.workspaces.forEach((w, i) => {
    const it = el('div', 'item'); it.append(el('span', 'grow mono', w));
    const rm = el('button', 'btn ghost danger', 'Entfernen');
    rm.onclick = async () => { s.workspaces.splice(i, 1); await saveSettings(); loadSettingsView(); };
    it.append(rm); box.append(it);
  });
}
document.querySelectorAll('.theme-card').forEach((c) => (c.onclick = async () => { st.settings.theme = c.dataset.theme; await saveSettings(); }));
$('#addWs').onclick = async () => {
  const dir = await T.dialog.open({ directory: true, multiple: false, title: 'Arbeitsordner wählen' });
  if (!dir || st.settings.workspaces.includes(dir)) return;
  st.settings.workspaces.push(dir); await saveSettings(); loadSettingsView();
};
$('#setAuto').onchange = (e) => { st.settings.autocompact = e.target.checked; saveSettings(); };
$('#setCtx').onchange = (e) => { st.settings.num_ctx = Math.max(2048, parseInt(e.target.value) || 16384); saveSettings(); };
$('#setSteps').onchange = (e) => { st.settings.max_steps = Math.min(200, Math.max(1, parseInt(e.target.value) || 30)); saveSettings(); };
$('#setUrl').onchange = (e) => { st.settings.ollama_url = e.target.value.trim().replace(/\/$/, '') || 'http://127.0.0.1:11434'; saveSettings(); };

/* ---------------- boot ---------------- */
(async () => {
  st.settings = await invoke('get_settings');
  applyTheme();
  st.cmds = await invoke('slash_commands');
  await Promise.all([refreshChats(), refreshModels()]);
  if (st.chats.length) await openChat(st.chats[0].id); else renderChat();
  input.focus();
})();
