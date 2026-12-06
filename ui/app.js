'use strict';
const T = window.__TAURI__;
const invoke = T.core.invoke;
const listen = T.event.listen;
const $ = (s) => document.querySelector(s);
const el = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text != null) e.textContent = text; return e; };
const ask = (msg, title) => T.dialog.ask(msg, { title: title || 'Lama Code', kind: 'warning' });

const st = {
  settings: null, chats: [], chat: null, running: new Set(), cmds: [], models: [], live: null, pulls: {}, permQueue: [],
  queue: {}, atts: [], files: null, platform: '', usage: {},
};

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
const fmtDur = (ms) => ms < 60e3 ? (ms / 1e3).toFixed(1).replace('.', ',') + ' s' : Math.floor(ms / 60e3) + ' min ' + Math.floor(ms % 60e3 / 1e3) + ' s';
const fmtK = (n) => n >= 1000 ? Math.round(n / 1000) + 'k' : String(n);

/* ---------------- diff: added lines green, removed lines red ---------------- */
function fillDiff(pre, d) {
  pre.replaceChildren();
  pre.classList.add('diff');
  for (const line of d.replace(/\n$/, '').split('\n')) {
    const c = /^(\+\+\+|---)/.test(line) ? 'dh' : line[0] === '+' ? 'add' : line[0] === '-' ? 'del' : line.startsWith('@@') ? 'hunk' : '';
    pre.append(el('span', c, line + '\n'));
  }
}
const diffStat = (d) => { let a = 0, r = 0; for (const l of d.split('\n')) { if (/^\+(?!\+\+)/.test(l)) a++; else if (/^-(?!--)/.test(l)) r++; } return [a, r]; };

/* ---------------- rendering ---------------- */
const msgs = $('#messages');
const nearBottom = () => msgs.scrollHeight - msgs.scrollTop - msgs.clientHeight < 120;
const scroll = (force) => { if (force || nearBottom()) msgs.scrollTop = msgs.scrollHeight; };

function toolCard(name, args, state) {
  const d = el('details', 'tool');
  const s = el('summary');
  s.append(el('span', 'dot ' + state), el('span', null, name === 'spawn_agent' ? 'Sub-Agent' : name));
  const a = args && (args.command || args.path || args.query || args.url || args.task) || (args ? JSON.stringify(args) : '');
  s.append(el('b', null, a));
  d.append(s);
  d.result = el('pre'); d.append(d.result);
  return d;
}
function setToolResult(card, text, diff, image) {
  const dot = card.querySelector('.dot');
  dot.className = 'dot ' + (/^Error/.test(text) ? 'err' : 'ok');
  if (diff) {
    const [a, r] = diffStat(diff);
    const s = card.querySelector('summary');
    s.append(el('span', 'stat add', '+' + a), el('span', 'stat del', '−' + r));
    fillDiff(card.result, diff);
    card.open = true;
  } else card.result.textContent = text;
  if (image) { const img = el('img', 'shot'); img.src = 'data:image/png;base64,' + image; img.alt = 'Screenshot des Testbrowsers'; card.append(img); card.open = true; }
}
function thinkBlock(text, ms) {
  const d = el('details', 'thinking');
  d.append(el('summary', null, ms ? 'Gedanken · ' + fmtDur(ms) : 'Gedanken'));
  d.body = el('div', 'think-body', text || ''); d.append(d.body);
  return d;
}
function userBubble(text, extra, queued) {
  const d = el('div', 'msg-user' + (queued ? ' queued' : ''), text);
  for (const x of extra || []) d.append(el('span', 'tag', x));
  if (queued) d.append(el('div', 'small muted', 'In der Warteschlange'));
  return d;
}
function metaLine(m) {
  const parts = [(m.stopped ? 'Gestoppt nach ' : 'Fertig in ') + fmtDur(m.ms)];
  if (m.tokens) parts.push(m.tokens + ' Tokens');
  if (m.tps) parts.push(m.tps.toFixed(1).replace('.', ',') + ' Tokens/s');
  return el('div', 'meta', parts.join(' · '));
}

/** Append messages to `box`; tool results pair with the open tool cards in order. */
function renderMessages(box, list) {
  const pending = [];
  for (const m of list) {
    if (m.role === 'user') {
      if (m.auto) continue;
      if (m.compact) { const d = el('details', 'tool summary-box'); d.append(el('summary', null, 'Zusammenfassung des bisherigen Chats')); const b = el('div', 'msg-ai'); b.innerHTML = md(m.content); d.append(b); box.append(d); continue; }
      const u = userBubble(m.content);
      for (const img of m.images || []) { const i = el('img', 'thumb'); i.src = 'data:image/png;base64,' + img; i.alt = 'Angehängtes Bild'; u.append(i); }
      box.append(u);
    } else if (m.role === 'assistant') {
      if (m.thinking) box.append(thinkBlock(m.thinking, m.think_ms));
      if (m.content) { const d = el('div', 'msg-ai'); d.innerHTML = md(m.content); box.append(d); }
      for (const tc of m.tool_calls || []) { let a = tc.function.arguments; if (typeof a === 'string') try { a = JSON.parse(a); } catch { a = {}; } const card = toolCard(tc.function.name, a, 'ok'); pending.push(card); box.append(card); }
    } else if (m.role === 'tool') { const card = pending.shift(); if (card) setToolResult(card, m.content, m.diff, m.image); }
    else if (m.role === 'meta') box.append(m.undo ? el('div', 'info', m.undo) : metaLine(m));
  }
}

function renderChat() {
  const c = st.chat;
  msgs.replaceChildren();
  st.live = null;
  if (!c) { msgs.append(emptyState()); renderTodos(); return; }
  $('#chatTitle').value = c.title || 'Neuer Chat';
  if (c.private) msgs.append(el('div', 'banner', 'Privater Chat – wird nirgends gespeichert und beim Schließen der App gelöscht.'));
  if (c.archive && c.archive.length) {
    const d = el('details', 'archive');
    d.append(el('summary', null, 'Frühere Nachrichten vor dem Komprimieren (' + c.archive.length + ')'));
    d.ontoggle = () => { if (d.open && d.children.length === 1) renderMessages(d, c.archive); };
    msgs.append(d);
  }
  renderMessages(msgs, c.messages);
  for (const q of st.queue[c.id] || []) msgs.append(userBubble(q.text, q.atts.map((a) => a.name), true));
  if (!c.messages.length && !(st.queue[c.id] || []).length) msgs.append(emptyState());
  renderTodos();
  syncBar();
  scroll(true);
}
function emptyState() {
  const d = el('div', 'empty');
  d.append(el('h2', null, 'Was soll Lama Code tun?'));
  d.append(el('div', null, st.settings && st.settings.workspaces.length ? 'Wähle oben Ordner und Modell, dann schreib los.' : 'Füge zuerst unter Einstellungen einen Arbeitsordner hinzu.'));
  return d;
}
function renderTodos() {
  const box = $('#todos');
  const items = st.chat && Array.isArray(st.chat.todos) ? st.chat.todos : [];
  box.hidden = !items.length || items.every((t) => t.status === 'done');
  box.replaceChildren(...items.map((t) => el('div', 'todo ' + (t.status || 'pending'), (t.status === 'done' ? '✓ ' : t.status === 'in_progress' ? '▸ ' : '○ ') + t.text)));
}

function syncBar() {
  const c = st.chat; if (!c) return;
  const ws = $('#wsSelect'); ws.replaceChildren();
  if (!c.workspace) ws.append(new Option('Kein Ordner', ''));
  for (const w of st.settings.workspaces) ws.append(new Option(w.split(/[\\/]/).filter(Boolean).pop() || w, w));
  ws.value = c.workspace || '';
  ws.title = c.workspace || '';
  fillModels($('#modelSelect'), c.model, 'Modell wählen');
  $('#modeSelect').value = c.mode || 'normal';
  $('#modeSelect').className = 'pill mode-' + (c.mode || 'normal');
  const run = st.running.has(c.id);
  $('#stopBtn').hidden = !run;
  $('#hint').textContent = run ? 'Läuft … neue Nachrichten kommen in die Warteschlange' : 'Enter senden · Shift+Enter Zeile · Dateien hineinziehen';
  const u = st.usage[c.id] || {};
  $('#ctx').textContent = [u.max ? 'Kontext ' + fmtK(u.used) + ' / ' + fmtK(u.max) : '', u.cpu ? u.cpu + ' % auf CPU' : ''].filter(Boolean).join(' · ');
  $('#ctx').title = u.cpu ? 'Ein Teil des Modells passt nicht in den Grafikspeicher und läuft langsamer auf der CPU.' : '';
}
function fillModels(sel, value, empty) {
  sel.replaceChildren();
  if (!value) sel.append(new Option(empty, ''));
  const names = st.models.map((m) => m.name);
  if (value && !names.includes(value)) names.unshift(value);
  for (const n of names) sel.append(new Option(n, n));
  sel.value = value || '';
}

const lockIcon = '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="5" y="11" width="14" height="10" rx="2"/><path d="M8 11V7a4 4 0 0 1 8 0v4"/></svg>';
function renderChatList() {
  const q = $('#chatSearch').value.toLowerCase();
  const list = $('#chatList'); list.replaceChildren();
  const day = 864e5, now = Date.now();
  let group = '';
  for (const c of st.chats) {
    if (q && !(c.title || '').toLowerCase().includes(q)) continue;
    const g = now - c.updated < day ? 'Heute' : now - c.updated < 7 * day ? 'Letzte 7 Tage' : 'Älter';
    if (g !== group) { list.append(el('div', 'group', g)); group = g; }
    const b = el('button', 'chat-item' + (st.chat && st.chat.id === c.id ? ' active' : '') + (c.locked ? ' locked' : ''));
    if (c.locked) { const i = el('i'); i.innerHTML = lockIcon; b.append(i); }
    b.append(el('span', null, c.locked ? 'Gesperrter Chat' : c.title || 'Neuer Chat'));
    if (c.private) b.append(el('small', 'tag', 'privat'));
    if (st.running.has(c.id)) b.append(el('span', 'dot run'));
    const del = el('span', 'del', '×'); del.title = 'Löschen'; del.setAttribute('role', 'button'); del.setAttribute('aria-label', 'Chat löschen');
    del.onclick = async (e) => {
      e.stopPropagation();
      if (!await ask((st.running.has(c.id) ? 'Der Chat läuft noch und wird gestoppt. ' : '') + 'Chat endgültig löschen?')) return;
      await invoke('delete_chat', { id: c.id }).catch(alert);
      st.running.delete(c.id); delete st.queue[c.id];
      if (st.chat && st.chat.id === c.id) st.chat = null;
      await refreshChats(); renderChat();
    };
    b.append(del);
    b.onclick = () => c.locked ? unlockThen(() => openChat(c.id)) : openChat(c.id);
    list.append(b);
  }
}

/* ---------------- live streaming (batched per frame) ---------------- */
let buf = '', thinkBuf = '', frame = 0;
function flush() {
  frame = 0;
  if (!st.live) return;
  const stick = nearBottom();
  if (thinkBuf) {
    if (!st.live.think) { st.live.think = thinkBlock(''); st.live.think.open = true; st.live.think.firstChild.textContent = 'Denkt …'; st.live.box.before(st.live.think); st.live.t0 = Date.now(); }
    st.live.think.body.textContent += thinkBuf; thinkBuf = '';
    st.live.think.body.scrollTop = st.live.think.body.scrollHeight;
  }
  if (buf) {
    if (st.live.think && st.live.think.open && !st.live.text) { st.live.think.open = false; st.live.think.firstChild.textContent = 'Gedanken · ' + fmtDur(Date.now() - st.live.t0); }
    st.live.text += buf; buf = ''; st.live.box.innerHTML = md(st.live.text);
  }
  if (stick) scroll(true);
}
function liveBox() {
  if (!st.live) { const box = el('div', 'msg-ai'); msgs.append(box); st.live = { box, text: '', think: null }; }
  return st.live;
}
function endLive() { flush(); st.live = null; }

listen('agent', (e) => {
  const p = e.payload;
  if (p.kind === 'permission') { st.permQueue.push(p); showPerm(); return; }
  if (p.kind === 'done') { done(p.chat); return; }
  if (p.kind === 'usage') { Object.assign(st.usage[p.chat] ||= {}, p); if (st.chat && st.chat.id === p.chat) syncBar(); return; }
  if (!st.chat || p.chat !== st.chat.id) return;
  if (p.kind === 'token') { liveBox(); buf += p.text; if (!frame) frame = requestAnimationFrame(flush); }
  else if (p.kind === 'thinking') { liveBox(); thinkBuf += p.text; if (!frame) frame = requestAnimationFrame(flush); }
  else if (p.kind === 'tool_start') { endLive(); const card = toolCard(p.name, p.args, 'run'); msgs.append(card); (st.cards ||= []).push(card); scroll(); }
  else if (p.kind === 'tool_end') { const card = (st.cards || []).shift(); if (card) { setToolResult(card, p.result, p.diff, p.image); scroll(); } }
  else if (p.kind === 'sub') {
    st.subs ||= {};
    if (p.state === 'start') { endLive(); const card = toolCard('spawn_agent', { task: p.task + (p.model ? '  (' + p.model + ')' : '') }, 'run'); st.subs[p.index] = card; msgs.append(card); scroll(); }
    else if (st.subs[p.index]) setToolResult(st.subs[p.index], p.result);
  }
  else if (p.kind === 'todos') { st.chat.todos = p.items; renderTodos(); }
  else if (p.kind === 'mode') { st.chat.mode = p.mode; syncBar(); }
  else if (p.kind === 'info' || p.kind === 'memory') { endLive(); msgs.append(el('div', 'info', p.message)); scroll(); }
  else if (p.kind === 'error') { endLive(); msgs.append(el('div', 'error', p.message)); scroll(); }
});

/** A run ended: start the next queued message, refresh the view. */
async function done(id) {
  st.running.delete(id);
  if (st.chat && st.chat.id === id) await openChat(id, true);
  const next = (st.queue[id] || []).shift(); // after the redraw, so the first queued bubble is this one
  if (next) dispatch(id, next.text, next.atts, true);
  else refreshChats();
}

/* ---------------- permission dialog ---------------- */
const perm = $('#perm');
function showPerm() {
  if (perm.open || !st.permQueue.length) return;
  const p = st.permQueue[0];
  const chat = st.chats.find((c) => c.id === p.chat);
  $('#permTitle').textContent = (p.danger ? 'Gefährlich: ' : '') + p.title + (chat && (!st.chat || st.chat.id !== p.chat) ? ' — ' + chat.title : '');
  const pre = $('#permDetail');
  pre.classList.remove('diff');
  if (p.diff) fillDiff(pre, p.diff); else pre.textContent = p.detail;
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

/* ---------------- password (encrypted chats) ---------------- */
const pw = $('#pw');
let pwDone = null, pwSetup = false;
function pwDialog(setup) {
  pwSetup = setup;
  $('#pwTitle').textContent = setup ? 'Passwort für deine Chats festlegen' : 'Chats entsperren';
  $('#pwText').textContent = setup
    ? 'Chats werden verschlüsselt und schreibgeschützt gespeichert. Schreiben geht ohne Passwort, lesen nur mit. Ohne Passwort sind die Chats für immer verloren – es gibt kein Zurücksetzen.'
    : 'Gib dein Passwort ein, um deine gespeicherten Chats zu lesen.';
  $('#pwInput2').hidden = !setup;
  $('#pwInput').autocomplete = setup ? 'new-password' : 'current-password';
  $('#pwOk').textContent = setup ? 'Festlegen' : 'Entsperren';
  $('#pwSkip').hidden = setup;
  $('#pwErr').textContent = '';
  $('#pwInput').value = $('#pwInput2').value = '';
  pw.showModal();
  $('#pwInput').focus();
  return new Promise((r) => (pwDone = r));
}
pw.addEventListener('cancel', (e) => { if (pwSetup) e.preventDefault(); });
pw.addEventListener('close', () => { const r = pwDone; pwDone = null; if (r) r(false); });
$('#pwSkip').onclick = () => pw.close();
$('#pwForm').onsubmit = async (e) => {
  e.preventDefault();
  const a = $('#pwInput').value;
  if (pwSetup && a !== $('#pwInput2').value) { $('#pwErr').textContent = 'Die Passwörter sind nicht gleich.'; return; }
  $('#pwOk').disabled = true;
  try {
    await invoke(pwSetup ? 'setup_password' : 'unlock', { password: a });
    const r = pwDone; pwDone = null; pw.close(); if (r) r(true);
  } catch (err) { $('#pwErr').textContent = String(err); }
  $('#pwOk').disabled = false;
};
async function unlockThen(fn) {
  if (await pwDialog(false)) { await refreshChats(); await fn(); }
}

/* ---------------- chat actions ---------------- */
async function refreshChats() { st.chats = await invoke('list_chats'); renderChatList(); }
async function leave(id) { if (st.chat && st.chat.id !== id) invoke('end_session', { chat: st.chat.id }); }
async function openChat(id, keepFiles) {
  show('chat');
  await leave(id);
  try { st.chat = await invoke('load_chat', { id }); } catch (e) { alert(e); return; }
  st.cards = []; st.subs = {};
  if (!keepFiles) st.files = null;
  renderChat(); renderChatList();
}
async function newChat(priv) {
  let c;
  try { c = await invoke('new_chat', { workspace: st.chat && st.chat.workspace || null, private: !!priv }); } catch (e) { alert(e); return; }
  await refreshChats();
  await openChat(c.id);
  $('#input').focus();
}
function dispatch(id, text, atts, fromQueue) {
  st.running.add(id); st.cards = []; st.subs = {};
  if (st.chat && st.chat.id === id) {
    if (fromQueue) { const q = msgs.querySelector('.msg-user.queued'); if (q) q.remove(); }
    const empty = msgs.querySelector('.empty'); if (empty) empty.remove();
    if (!text.startsWith('/')) msgs.append(userBubble(text, atts.map((a) => a.name)));
    syncBar(); scroll(true);
  }
  renderChatList();
  invoke('send_message', { chat: id, text, attachments: atts }).catch((e) => { msgs.append(el('div', 'error', String(e))); done(id); });
}
async function send() {
  const text = input.value.trim();
  if (!text && !st.atts.length) return;
  if (!st.chat) await newChat();
  if (!st.chat) return;
  const atts = st.atts; st.atts = []; renderAtts();
  input.value = ''; hideMenu(); autosize();
  const id = st.chat.id;
  if (st.running.has(id)) {
    (st.queue[id] ||= []).push({ text, atts });
    msgs.append(userBubble(text, atts.map((a) => a.name), true)); scroll(true);
    return;
  }
  dispatch(id, text, atts);
}

const input = $('#input');
$('#sendBtn').onclick = send;
$('#stopBtn').onclick = () => st.chat && invoke('stop', { chat: st.chat.id });
$('#newChat').onclick = () => newChat(false);
$('#newPrivate').onclick = () => newChat(true);
$('#chatSearch').oninput = renderChatList;
async function patchChat(fields) {
  try { st.chat = await invoke('update_chat', { id: st.chat.id, ...fields }); } catch (err) { alert(err); }
  syncBar();
}
$('#chatTitle').onchange = async (e) => { if (!st.chat) return; await patchChat({ title: e.target.value }); refreshChats(); };
$('#modelSelect').onchange = async (e) => {
  if (!st.chat || !e.target.value) return;
  await patchChat({ model: e.target.value });
  st.settings = await invoke('patch_settings', { patch: { model: e.target.value } });
};
$('#wsSelect').onchange = (e) => { if (st.chat && e.target.value) { st.files = null; patchChat({ workspace: e.target.value }); } };
$('#modeSelect').onchange = (e) => { if (st.chat) patchChat({ mode: e.target.value }); };
$('#undoBtn').onclick = async () => {
  if (!st.chat || !await ask('Alle Dateiänderungen der letzten Aufgabe zurücknehmen?')) return;
  try { await invoke('undo', { chat: st.chat.id }); await openChat(st.chat.id, true); } catch (e) { alert(e); }
};

/* ---------------- attachments ---------------- */
const baseName = (p) => p.split(/[\\/]/).pop();
function renderAtts() {
  const box = $('#atts');
  box.hidden = !st.atts.length;
  box.replaceChildren(...st.atts.map((a, i) => {
    const t = el('span', 'tag att', a.name);
    const x = el('button', 'x', '×'); x.type = 'button'; x.setAttribute('aria-label', a.name + ' entfernen');
    x.onclick = () => { st.atts.splice(i, 1); renderAtts(); };
    t.append(x); return t;
  }));
}
const addPaths = (paths) => { for (const p of paths || []) st.atts.push({ name: baseName(p), path: p }); renderAtts(); };
$('#attachBtn').onclick = async () => {
  const r = await T.dialog.open({ multiple: true, title: 'Dateien, ZIPs oder Bilder anhängen' });
  addPaths(r && (Array.isArray(r) ? r : [r]));
};
listen('tauri://drag-drop', (e) => { if (!$('#view-chat').hidden) addPaths(e.payload.paths); });
input.addEventListener('paste', (e) => {
  for (const f of e.clipboardData.files) {
    if (!f.type.startsWith('image/')) continue;
    e.preventDefault();
    const r = new FileReader();
    r.onload = () => { st.atts.push({ name: f.name || 'bild.png', data: String(r.result).split(',')[1] }); renderAtts(); };
    r.readAsDataURL(f);
  }
});

/* ---------------- composer menu: /commands and @files ---------------- */
const menu = $('#slashMenu');
let menuSel = 0, menuItems = [];
function autosize() { input.style.height = 'auto'; input.style.height = Math.min(input.scrollHeight, 240) + 'px'; }
function hideMenu() { menu.hidden = true; menuItems = []; }
async function updateMenu() {
  const v = input.value, before = v.slice(0, input.selectionStart);
  const at = before.match(/(^|\s)@([^\s]*)$/);
  if (at && st.chat) {
    if (!st.files) st.files = await invoke('list_files', { chat: st.chat.id });
    const q = at[2].toLowerCase();
    menuItems = st.files.filter((f) => f.toLowerCase().includes(q)).slice(0, 40).map((f) => ({
      n: '@' + f, d: '', pick: () => { const start = before.length - at[2].length; input.value = v.slice(0, start) + f + ' ' + v.slice(input.selectionStart); input.selectionStart = input.selectionEnd = start + f.length + 1; },
    }));
  } else if (v.startsWith('/') && !/\s/.test(v)) {
    const q = v.slice(1).toLowerCase();
    menuItems = st.cmds.filter((c) => c.name.toLowerCase().includes(q)).slice(0, 40).map((c) => ({ n: '/' + c.name, d: c.description, pick: () => { input.value = '/' + c.name + ' '; } }));
  } else menuItems = [];
  if (!menuItems.length) return hideMenu();
  menuSel = Math.min(menuSel, menuItems.length - 1);
  menu.replaceChildren(...menuItems.map((c, i) => {
    const b = el('button', i === menuSel ? 'sel' : '');
    b.type = 'button';
    b.append(el('span', 'n', c.n), el('span', 'd', c.d));
    b.onmousedown = (e) => { e.preventDefault(); pickMenu(i); };
    return b;
  }));
  menu.hidden = false;
  const sel = menu.querySelector('.sel'); if (sel) sel.scrollIntoView({ block: 'nearest' });
}
function pickMenu(i) { menuItems[i].pick(); hideMenu(); input.focus(); }
input.addEventListener('input', () => { autosize(); menuSel = 0; updateMenu(); });
input.addEventListener('keydown', (e) => {
  if (!menu.hidden && menuItems.length) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); menuSel = (menuSel + (e.key === 'ArrowDown' ? 1 : -1) + menuItems.length) % menuItems.length; updateMenu(); return; }
    if (e.key === 'Tab') { e.preventDefault(); pickMenu(menuSel); return; }
    if (e.key === 'Escape') { hideMenu(); return; }
  }
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(); }
});
document.addEventListener('keydown', (e) => {
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'n') { e.preventDefault(); newChat(e.shiftKey); }
  if (e.key === 'Escape' && st.chat && st.running.has(st.chat.id) && document.activeElement === input && menu.hidden) invoke('stop', { chat: st.chat.id });
});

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
    del.onclick = async () => { if (await ask(m.name + ' löschen?')) { await invoke('delete_model', { name: m.name }).catch(alert); loadModelsView(); } };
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
async function patch(p) { try { st.settings = await invoke('patch_settings', { patch: p }); } catch (e) { alert(e); } applyTheme(); }
function applyTheme() {
  const custom = st.settings.theme === 'glass' && st.platform !== 'macos';
  document.body.className = 'theme-' + st.settings.theme + (st.platform === 'linux' ? ' no-vibrancy' : '') + (custom ? ' custom-chrome' : '') + ' os-' + st.platform;
  document.querySelectorAll('.theme-card').forEach((c) => c.classList.toggle('active', c.dataset.theme === st.settings.theme));
}
async function loadSettingsView() {
  const s = st.settings;
  applyTheme();
  $('#setAuto').checked = s.autocompact; $('#setCtx').value = s.ctx_override; $('#setSteps').value = s.max_steps; $('#setUrl').value = s.ollama_url;
  $('#setHeadless').checked = s.browser_headless;
  fillModels($('#setSub'), s.subagent_model, 'wie Chat-Modell');
  if (s.subagent_model) $('#setSub').prepend(new Option('wie Chat-Modell', ''));
  $('#chatDir').textContent = (await invoke('store_status')).chat_dir;
  const box = $('#wsList'); box.replaceChildren();
  if (!s.workspaces.length) box.append(el('div', 'item muted', 'Noch kein Ordner freigegeben.'));
  s.workspaces.forEach((w, i) => {
    const it = el('div', 'item'); it.append(el('span', 'grow mono', w));
    const rm = el('button', 'btn ghost danger', 'Entfernen');
    rm.onclick = async () => { await patch({ workspaces: s.workspaces.filter((_, j) => j !== i) }); loadSettingsView(); };
    it.append(rm); box.append(it);
  });
}
document.querySelectorAll('.theme-card').forEach((c) => (c.onclick = () => patch({ theme: c.dataset.theme })));
$('#addWs').onclick = async () => {
  const dir = await T.dialog.open({ directory: true, multiple: false, title: 'Arbeitsordner wählen' });
  if (!dir || st.settings.workspaces.includes(dir)) return;
  await patch({ workspaces: [...st.settings.workspaces, dir] }); loadSettingsView();
};
$('#setAuto').onchange = (e) => patch({ autocompact: e.target.checked });
$('#setCtx').onchange = (e) => patch({ ctx_override: Math.max(0, parseInt(e.target.value) || 0) });
$('#setSteps').onchange = (e) => patch({ max_steps: Math.min(200, Math.max(1, parseInt(e.target.value) || 50)) });
$('#setSub').onchange = (e) => patch({ subagent_model: e.target.value });
$('#setHeadless').onchange = (e) => patch({ browser_headless: e.target.checked });
$('#setUrl').onchange = (e) => patch({ ollama_url: e.target.value.trim().replace(/\/$/, '') || 'http://127.0.0.1:11434' });
$('#lockBtn').onclick = async () => {
  await invoke('lock');
  if (st.chat && !st.chat.private) st.chat = null;
  await refreshChats(); renderChat();
};
listen('settings-changed', async () => { st.settings = await invoke('get_settings'); if (!$('#view-settings').hidden) loadSettingsView(); });

/* ---------------- window (Glass on Linux/Windows draws its own title bar) ---------------- */
const win = T.window.getCurrentWindow();
$('#winClose').onclick = () => win.close();
$('#winMin').onclick = () => win.minimize();
$('#winMax').onclick = () => win.toggleMaximize();
listen('closing', () => { $('#closing').hidden = false; });

/* ---------------- boot ---------------- */
(async () => {
  [st.settings, st.platform, st.cmds] = await Promise.all([invoke('get_settings'), invoke('platform'), invoke('slash_commands')]);
  applyTheme();
  const s = await invoke('store_status');
  if (!s.setup) await pwDialog(true);
  else if (!s.unlocked) await pwDialog(false);
  await Promise.all([refreshChats(), refreshModels()]);
  const first = st.chats.find((c) => !c.locked);
  if (first) await openChat(first.id); else renderChat();
  input.focus();
})();
