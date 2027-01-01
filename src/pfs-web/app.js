/* PFS 管理控制台 · 遵循 PFS-UI-001 v1.0.1 视觉设计规范
   纯静态前端，调用同源 /api/v1；无内联样式、无外部字体。 */
'use strict';

const $ = (s, r = document) => r.querySelector(s);
const $$ = (s, r = document) => Array.from(r.querySelectorAll(s));
const PAGE_SIZE = 8;

const state = {
  token: localStorage.getItem('pfs_token') || '',
  user: null,
  tab: 'files',
  path: '/',
  usage: null,
  stats: null,
  renderSeq: 0,
  auditTimer: null,
  statsTimer: null,
  users: [],
  userFilter: { tab: 'all', q: '', sort: 'username', dir: 'asc', page: 1 },
  auditFilter: { action: '', result: '', days: '' },
  auditPages: [],
  auditPageIdx: 0,
  focusCleanup: null,
};

function esc(s) {
  return String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}
function fmtSize(n) {
  if (n === null || n === undefined) return '-';
  const sign = n < 0 ? '-' : '';
  const abs = Math.abs(Number(n));
  let v = abs / 1024, i = 0;
  if (v < 1) return sign + abs + ' B';
  const u = ['KiB', 'MiB', 'GiB', 'TiB'];
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
  return sign + v.toFixed(v >= 100 ? 0 : 1) + ' ' + u[i];
}
function fmtDate(s) { return String(s || '').replace('T', ' ').slice(0, 16); }
function initials(name) { return String(name || '?').slice(0, 2).toUpperCase(); }

function toast(msg, isError = false) {
  const host = $('#toast-host');
  if (!host) return;
  const el = document.createElement('div');
  el.className = 'toast' + (isError ? ' err' : '');
  el.textContent = msg;
  host.appendChild(el);
  setTimeout(() => el.remove(), 4000);
}
function makeError(message, status, code, detail, requestId) {
  const e = new Error(message);
  e.status = status; e.code = code; e.detail = detail; e.requestId = requestId;
  return e;
}
function explainError(err, ctx = {}) {
  const code = err.code || '';
  const detail = String(err.detail || '');
  switch (code) {
    case 'PFS-0401':
      if (ctx.login) return /lock/i.test(detail) ? '账号已临时锁定，请 15 分钟后再试' : '用户名或密码错误';
      return '登录已过期，请重新登录';
    case 'PFS-0400': return '输入有误：' + (detail || '请检查填写内容');
    case 'PFS-0403': return '权限不足：当前账号无权执行此操作，请使用管理员账号登录';
    case 'PFS-0404': return '目标不存在或已被删除，请刷新后重试';
    case 'PFS-0409': return '同名文件已存在：可勾选「覆盖同名文件」后重试，或先删除原文件';
    case 'PFS-0410': return '分享已撤销或已过期，请联系分享者重新生成';
    case 'PFS-0411': return '上传缺少文件大小信息，请重试';
    case 'PFS-0413': {
      const size = ctx.size !== undefined ? ctx.size : err.size;
      if (ctx.usage && size !== undefined) {
        const credit = err.credit || 0;
        const remain = Math.max(0, ctx.usage.quota_bytes - ctx.usage.used_bytes + credit);
        const extra = credit ? `，覆盖原文件可释放 ${fmtSize(credit)}` : '';
        return `配额不足：本次上传 ${fmtSize(size)}，可用配额 ${fmtSize(remain)}（已用 ${fmtSize(ctx.usage.used_bytes)} / 总额 ${fmtSize(ctx.usage.quota_bytes)}${extra}）。请删除多余文件或联系管理员调高配额`;
      }
      if (/too large|max_file|max body/i.test(detail)) return '文件超过单文件大小上限（2 GiB）';
      return '配额不足：请删除多余文件或联系管理员调高配额';
    }
    case 'PFS-0429': return '操作过于频繁，请稍后再试';
    case 'PFS-0500': return '服务器处理失败，请稍后重试（请求编号 ' + (err.requestId || '未知') + '）';
    case 'PFS-0507': return '磁盘空间不足，请联系管理员';
    default:
      if (err.status === 401) return '登录已过期，请重新登录';
      if (err.status === 403) return '权限不足：当前账号无权执行此操作';
      if (err.status === 413) return '上传内容过大，超出系统限制';
      return detail || err.message || '操作失败，请稍后重试';
  }
}

async function api(method, path, body, isRaw = false) {
  const headers = {};
  if (state.token) headers['Authorization'] = 'Bearer ' + state.token;
  if (body !== undefined && !(body instanceof Blob) && !(body instanceof File)) headers['Content-Type'] = 'application/json';
  const resp = await fetch('/api/v1' + path, {
    method, headers, cache: 'no-store',
    body: body === undefined ? undefined : (body instanceof Blob || body instanceof File ? body : JSON.stringify(body)),
  });
  if (resp.status === 401 && !path.startsWith('/auth/login')) {
    logoutLocal();
    throw makeError('登录已过期，请重新登录', 401, 'PFS-0401');
  }
  let data = null;
  if (resp.status !== 204) data = await resp.json().catch(() => null);
  if (!resp.ok) {
    const e = data?.error || {};
    throw makeError(e.message || '请求失败 ' + resp.status, resp.status, e.code, e.message, e.request_id);
  }
  return isRaw ? resp.blob() : data;
}
async function fetchReady() {
  const resp = await fetch('/readyz', { cache: 'no-store' });
  const data = await resp.json().catch(() => ({}));
  return { ok: resp.ok, status: resp.status, data };
}

/* ---------- 通用 UI 组件 ---------- */
function skeletonTable(cols = 5, rows = 5) {
  const cells = Array.from({ length: cols }, (_, i) => `<div class="sk sk-cell${i === 0 ? ' sk-wide' : ''}"></div>`).join('');
  return `<div class="card"><div class="card-head"><div class="sk sk-k"></div></div>
    ${Array.from({ length: rows }, () => `<div class="sk-row">${cells}</div>`).join('')}</div>`;
}
function emptyState(title, desc, acts = '') {
  return `<div class="empty"><div class="ico" aria-hidden="true">□</div>
    <h5>${esc(title)}</h5><p>${esc(desc)}</p>${acts ? `<div class="acts">${acts}</div>` : ''}</div>`;
}
function errorState(title, detail, code = '', acts = '') {
  return `<div class="errorstate"><div class="ico" aria-hidden="true">!</div>
    <h5>${esc(title)}</h5><p>${esc(detail)}</p>
    ${code ? `<span class="code">${esc(code)}</span>` : ''}
    ${acts ? `<div class="acts">${acts}</div>` : ''}</div>`;
}
function quotaMeter(used, quota) {
  const pct = quota > 0 ? Math.min(100, Math.max(0, used / quota * 100)) : 0;
  const cls = pct >= 100 ? 'full' : pct >= 80 ? 'warn' : '';
  const label = pct >= 100 ? '已满' : Math.round(pct) + '%';
  return `<div class="quota"><progress class="bar ${cls}" max="100" value="${pct.toFixed(1)}" aria-label="配额使用率 ${label}"></progress>
    <span class="txt">${esc(fmtSize(used))} / ${esc(fmtSize(quota))} · ${label}</span></div>`;
}
function badgeStatus(s) {
  return s === 'active'
    ? '<span class="badge badge-success"><i class="dot"></i>启用</span>'
    : '<span class="badge badge-neutral"><i class="dot"></i>已禁用</span>';
}
function badgeRole(r) {
  return r === 'admin'
    ? '<span class="badge badge-primary">admin</span>'
    : '<span class="badge badge-neutral">user</span>';
}
function badgeResult(r) {
  if (r === 'ok') return '<span class="badge badge-success"><i class="dot"></i>ok</span>';
  if (r === 'denied') return '<span class="badge badge-danger"><i class="dot"></i>denied</span>';
  return '<span class="badge badge-warning"><i class="dot"></i>' + esc(r || 'error') + '</span>';
}
function setPageHead(title, sub, actionsHtml = '') {
  $('#page-title').textContent = title;
  $('#page-sub').textContent = sub || '';
  $('#page-actions').innerHTML = actionsHtml;
}
function startLoad(cols = 5) {
  const seq = ++state.renderSeq;
  const t = setTimeout(() => {
    if (seq === state.renderSeq && $('#content')) $('#content').innerHTML = skeletonTable(cols);
  }, 300);
  return { seq, done: () => clearTimeout(t) };
}
function isCurrent(seq) { return seq === state.renderSeq; }

function trapFocus(root, onClose) {
  const prev = document.activeElement;
  const sel = 'a[href],button:not([disabled]),input:not([disabled]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';
  const onKey = e => {
    if (e.key === 'Escape') { e.preventDefault(); onClose(); return; }
    if (e.key !== 'Tab') return;
    const nodes = $$(sel, root).filter(n => n.offsetParent !== null);
    if (!nodes.length) return;
    const first = nodes[0], last = nodes[nodes.length - 1];
    if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); }
    else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
  };
  document.addEventListener('keydown', onKey);
  return () => { document.removeEventListener('keydown', onKey); if (prev && prev.focus) prev.focus(); };
}
function closeOverlay() {
  $('#overlay-root').innerHTML = '';
  if (state.focusCleanup) { state.focusCleanup(); state.focusCleanup = null; }
}
function openModal(opts) {
  closeOverlay();
  const {
    title, sub = '', body = '', submitLabel = '确定', submitVariant = 'primary',
    onSubmit, onOpen, large = false, ctx = {}, hideSubmit = false,
  } = opts;
  const root = $('#overlay-root');
  root.innerHTML = `<div class="overlay" id="modal-overlay"><form class="modal${large ? ' lg' : ''}" id="modal-form" role="dialog" aria-modal="true" aria-label="${esc(title)}">
    <div class="modal-head"><div><h4>${esc(title)}</h4>${sub ? `<p>${esc(sub)}</p>` : ''}</div>
      <button type="button" class="x-btn" data-close aria-label="关闭">×</button></div>
    <div class="modal-body">${body}</div>
    <div class="modal-foot"><button type="button" class="btn btn-secondary" data-close>取消</button>
      ${hideSubmit ? '' : `<button type="submit" class="btn btn-${submitVariant}" data-submit>${esc(submitLabel)}</button>`}</div>
  </form></div>`;
  const form = $('#modal-form');
  state.focusCleanup = trapFocus(form, closeOverlay);
  $$('[data-close]', form).forEach(b => b.onclick = closeOverlay);
  $('#modal-overlay').onclick = e => { if (e.target.id === 'modal-overlay') closeOverlay(); };
  if (onOpen) onOpen(form);
  const submitBtn = form.querySelector('[data-submit]');
  let submitting = false;
  form.onsubmit = async e => {
    e.preventDefault();
    if (submitting) return;
    submitting = true;
    if (submitBtn) { submitBtn.disabled = true; submitBtn.innerHTML = '<span class="spin"></span> 处理中…'; }
    try {
      const keep = onSubmit ? await onSubmit(new FormData(form), form) : undefined;
      if (keep !== false) closeOverlay();
    } catch (err) {
      if (err.status === 401) { closeOverlay(); return; }
      toast(explainError(err, ctx), true);
    } finally {
      submitting = false;
      if (submitBtn) { submitBtn.disabled = false; submitBtn.textContent = submitLabel; }
    }
  };
  const first = form.querySelector('input:not([type=hidden]),select,button:not([data-close])');
  if (first) first.focus();
}
function openDrawer(opts) {
  closeOverlay();
  const { title, sub = '', body = '', submitLabel = '保存更改', onSubmit, onOpen } = opts;
  const root = $('#overlay-root');
  root.innerHTML = `<div class="drawer-overlay" id="drawer-overlay"><form class="drawer" id="drawer-form" role="dialog" aria-modal="true" aria-label="${esc(title)}">
    <div class="drawer-head"><div><h4>${esc(title)}</h4><div class="sub">${esc(sub)}</div></div>
      <button type="button" class="x-btn" data-close aria-label="关闭">×</button></div>
    <div class="drawer-body">${body}</div>
    <div class="drawer-foot"><button type="button" class="btn btn-secondary" data-close>取消</button>
      <button type="submit" class="btn btn-primary" data-submit>${esc(submitLabel)}</button></div>
  </form></div>`;
  const form = $('#drawer-form');
  state.focusCleanup = trapFocus(form, closeOverlay);
  $$('[data-close]', form).forEach(b => b.onclick = closeOverlay);
  $('#drawer-overlay').onclick = e => { if (e.target.id === 'drawer-overlay') closeOverlay(); };
  if (onOpen) onOpen(form);
  const submitBtn = form.querySelector('[data-submit]');
  let submitting = false;
  form.onsubmit = async e => {
    e.preventDefault();
    if (submitting) return;
    submitting = true; submitBtn.disabled = true; submitBtn.innerHTML = '<span class="spin"></span> 处理中…';
    try { const keep = await onSubmit(new FormData(form), form); if (keep !== false) closeOverlay(); }
    catch (err) {
      if (err.status === 401) { closeOverlay(); return; }
      toast(explainError(err), true);
    } finally { submitting = false; submitBtn.disabled = false; submitBtn.textContent = submitLabel; }
  };
  const first = form.querySelector('input:not([type=hidden]),select');
  if (first) first.focus();
}
function confirmDanger(opts) {
  const { title, sub = '', consequences, confirmUsername, confirmLabel = '确认', onConfirm, body = '' } = opts;
  openModal({
    title, sub, submitLabel: confirmLabel, submitVariant: 'danger-solid',
    body: `${body}
      <div class="alert alert-danger"><div><b>将发生以下变更</b>${consequences}</div></div>
      <div class="field"><label for="danger-confirm">输入用户名以确认</label>
        <input id="danger-confirm" class="input" name="confirm_name" autocomplete="off" placeholder="${esc(confirmUsername)}" required></div>`,
    onOpen: form => {
      const btn = form.querySelector('[data-submit]');
      const inp = form.querySelector('[name="confirm_name"]');
      btn.disabled = true;
      inp.addEventListener('input', () => { btn.disabled = inp.value.trim() !== confirmUsername; });
    },
    onSubmit: async fd => {
      if (fd.get('confirm_name').trim() !== confirmUsername) throw new Error('用户名不匹配');
      await onConfirm(fd);
    },
  });
}

/* ---------- 会话与全局 ---------- */
function logoutLocal() {
  if (state.auditTimer) { clearInterval(state.auditTimer); state.auditTimer = null; }
  if (state.statsTimer) { clearInterval(state.statsTimer); state.statsTimer = null; }
  closeOverlay();
  state.token = ''; state.user = null; state.tab = 'files'; state.path = '/';
  state.usage = null; state.stats = null; state.users = []; state.renderSeq++;
  state.userFilter = { tab: 'all', q: '', sort: 'username', dir: 'asc', page: 1 };
  state.auditPages = []; state.auditPageIdx = 0;
  localStorage.removeItem('pfs_token'); localStorage.removeItem('pfs_user');
  sessionStorage.removeItem('pfs_token'); sessionStorage.removeItem('pfs_user');
  $('#content').innerHTML = '';
  $('#page-actions').innerHTML = '';
  $('#toast-host').innerHTML = '';
  $('#login-user').value = ''; $('#login-pass').value = '';
  $('#login-error').hidden = true; $('#login-error').textContent = '';
  $('#login-user-err').hidden = true; $('#login-pass-err').hidden = true;
  $('#login-submit').disabled = false; $('#login-submit').textContent = '登录';
  $('#app-view').hidden = true; $('#login-view').hidden = false;
  $('#side').classList.remove('open');
  if (location.pathname !== '/' || location.search || location.hash) history.replaceState(null, '', '/');
}
async function logout() {
  const token = state.token;
  if (token) {
    try {
      await fetch('/api/v1/auth/logout', { method: 'POST', headers: { Authorization: 'Bearer ' + token }, cache: 'no-store' });
    } catch { /* 网络异常也要清理本地会话 */ }
  }
  logoutLocal();
}
async function login(e) {
  e.preventDefault();
  const user = $('#login-user').value.trim(), pass = $('#login-pass').value;
  $('#login-error').hidden = true; $('#login-error').textContent = '';
  $('#login-user-err').hidden = true; $('#login-pass-err').hidden = true;
  if (!user || !pass) {
    if (!user) { $('#login-user-err').textContent = '请输入用户名'; $('#login-user-err').hidden = false; }
    if (!pass) { $('#login-pass-err').textContent = '请输入密码'; $('#login-pass-err').hidden = false; }
    return;
  }
  const btn = $('#login-submit');
  btn.disabled = true; btn.innerHTML = '<span class="spin"></span> 登录中…';
  try {
    const data = await api('POST', '/auth/login', { username: user, password: pass });
    state.token = data.token; state.user = data.user; state.tab = 'files'; state.path = '/';
    localStorage.setItem('pfs_token', data.token); localStorage.setItem('pfs_user', JSON.stringify(data.user));
    sessionStorage.removeItem('pfs_token'); sessionStorage.removeItem('pfs_user');
    $('#login-pass').value = '';
    history.replaceState(null, '', '/');
    enterApp();
  } catch (err) {
    $('#login-error').textContent = explainError(err, { login: true });
    $('#login-error').hidden = false;
  } finally {
    btn.disabled = false; btn.textContent = '登录';
  }
}
function enterApp() {
  const admin = state.user.role === 'admin';
  state.renderSeq++;
  $('#content').innerHTML = '';
  $('#login-view').hidden = true; $('#app-view').hidden = false;
  $('#side-user').textContent = state.user.username;
  $('#side-role').textContent = (admin ? '管理员' : '普通用户') + ' · 当前会话 30min';
  $('#nav-users').hidden = !admin; $('#nav-audit').hidden = !admin; $('#nav-status').hidden = !admin;
  const allowed = admin ? ['files', 'shares', 'users', 'audit', 'status'] : ['files', 'shares'];
  if (!allowed.includes(state.tab)) state.tab = 'files';
  renderTab();
}
function renderTab() {
  if (state.auditTimer) { clearInterval(state.auditTimer); state.auditTimer = null; }
  if (state.statsTimer) { clearInterval(state.statsTimer); state.statsTimer = null; }
  $$('#side-nav a').forEach(a => a.classList.toggle('on', a.dataset.tab === state.tab));
  $('#side').classList.remove('open');
  const views = { files: renderFiles, shares: renderShares, users: renderUsers, audit: renderAudit, status: renderStatus };
  Promise.resolve(views[state.tab]?.()).catch(err => {
    $('#content').innerHTML = errorState('页面加载失败', explainError(err), err.code || '', '<button class="btn btn-primary" id="btn-retry">重试</button>');
    const b = $('#btn-retry'); if (b) b.onclick = () => renderTab();
  });
  if (state.tab === 'audit') {
    state.auditTimer = setInterval(() => { if (state.tab === 'audit') refreshAudit(); }, 5000);
  }
}
function bindGlobal() {
  $('#login-form').addEventListener('submit', login);
  $('#toggle-pass').addEventListener('click', () => {
    const inp = $('#login-pass'), btn = $('#toggle-pass');
    const show = inp.type === 'password';
    inp.type = show ? 'text' : 'password';
    btn.textContent = show ? '隐藏密码' : '显示密码';
    btn.setAttribute('aria-label', show ? '隐藏密码' : '显示密码');
  });
  $('#logout-btn').addEventListener('click', () => logout());
  $('#menu-btn').addEventListener('click', () => $('#side').classList.toggle('open'));
  $('#side-nav').addEventListener('click', e => {
    const a = e.target.closest('a[data-tab]');
    if (!a) return;
    e.preventDefault();
    state.tab = a.dataset.tab;
    renderTab();
  });
  window.addEventListener('storage', e => {
    if (['pfs_token', 'pfs_user'].includes(e.key) && !e.newValue) logoutLocal();
  });
  window.addEventListener('pageshow', e => {
    if (!e.persisted) return;
    const token = localStorage.getItem('pfs_token');
    if (!token || token !== state.token) logoutLocal();
    else if (state.token) renderTab();
  });
  window.addEventListener('pagehide', () => {
    $('#content').innerHTML = '';
    $('#overlay-root').innerHTML = '';
  });
}
function boot() {
  bindGlobal();
  const saved = localStorage.getItem('pfs_user');
  if (state.token && saved) {
    try { state.user = JSON.parse(saved); enterApp(); }
    catch { logoutLocal(); }
  } else {
    logoutLocal();
  }
}

/* ---------- 工具 ---------- */
function downloadBlob(blob, name) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a'); a.href = url; a.download = name;
  document.body.appendChild(a); a.click(); a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10000);
}
function downloadCsv(name, headers, rows) {
  const cell = v => '"' + String(v ?? '').replace(/"/g, '""') + '"';
  const text = '\uFEFF' + [headers.map(cell).join(','), ...rows.map(r => r.map(cell).join(','))].join('\r\n');
  downloadBlob(new Blob([text], { type: 'text/csv;charset=utf-8' }), name);
}
function joinPath(dir, name) {
  return (dir === '/' ? '' : dir.replace(/\/$/, '')) + '/' + name.replace(/^\/+/, '');
}
function quotaFields(defaultBytes = 0, allocatableBytes = null, extraHint = '') {
  const mb = defaultBytes / 1024 ** 2;
  const unit = mb >= 1024 ? 'GiB' : 'MiB';
  const val = unit === 'GiB' ? (mb / 1024) : mb;
  const hint = allocatableBytes === null ? '' : '，可分配上限 ' + fmtSize(Math.max(0, allocatableBytes));
  return `<div class="field"><label for="f-quota">配额（数值 + 单位）</label>
    <div class="quota-row"><input id="f-quota" class="input" name="quota" type="number" min="0" step="any" value="${val ? val.toFixed(2) : ''}" required>
    <select class="input" name="unit" aria-label="配额单位"><option value="MiB"${unit === 'MiB' ? ' selected' : ''}>MiB</option>
    <option value="GiB"${unit === 'GiB' ? ' selected' : ''}>GiB</option></select></div>
    <p class="field-hint">当前：${esc(fmtSize(defaultBytes))}${esc(hint)} · 调整后下一次上传即生效${extraHint ? ' · ' + esc(extraHint) : ''}</p></div>`;
}
function quotaToBytes(fd, maxBytes = null) {
  const n = Number(fd.get('quota'));
  if (!Number.isFinite(n) || n < 0) throw new Error('配额必须是非负数');
  const unit = fd.get('unit');
  const bytes = Math.round(n * (unit === 'GiB' || unit === 'GB' ? 1024 ** 3 : 1024 ** 2));
  if (maxBytes !== null && bytes > maxBytes) {
    const delta = Math.round(bytes - maxBytes);
    throw new Error('超出可分配空间：已分配配额总和不能超过存储池（超出 ' + fmtSize(delta) + '，当前可分配上限 ' + fmtSize(Math.max(0, maxBytes)) + '）');
  }
  return bytes;
}
function alertInfo(title, text) {
  return `<div class="alert alert-info"><div><b>${esc(title)}</b>${esc(text)}</div></div>`;
}
function joinSegments(base, segs) {
  return segs.reduce((p, s) => joinPath(p, s), base);
}
function sanitizeRelPath(rel) {
  const segs = String(rel || '').split('/').filter(s => s && s !== '.' && s !== '..');
  if (!segs.length) return null;
  if (segs.some(s => /[\\/\x00-\x1f\x7f%]/.test(s) || s === '.trash')) return null;
  return segs.join('/');
}
async function readDirEntry(entry, prefix) {
  const reader = entry.createReader();
  const out = [];
  for (;;) {
    const batch = await new Promise((res, rej) => reader.readEntries(res, rej));
    if (!batch.length) break;
    for (const e of batch) {
      const p = prefix + '/' + e.name;
      if (e.isFile) {
        const file = await new Promise((res, rej) => e.file(res, rej));
        out.push({ file, rel: p.replace(/^\/+/, '') });
      } else if (e.isDirectory) {
        out.push(...await readDirEntry(e, p));
      }
    }
  }
  return out;
}
function openUploadModal(usage) {
  const MAX_FILES = 500;
  const MAX_FILE_BYTES = 2 * 1024 ** 3;
  const remain = Math.max(0, usage.quota_bytes - usage.used_bytes);
  const ctx = { usage };
  let mode = 'file';
  let picked = [];
  let formRef = null;

  function renderList() {
    if (!formRef) return;
    const summary = formRef.querySelector('#u-summary');
    const list = formRef.querySelector('#u-list');
    const submit = formRef.querySelector('[data-submit]');
    if (!picked.length) {
      summary.hidden = true; list.hidden = true;
      submit.disabled = false; submit.textContent = '开始上传';
      return;
    }
    const total = picked.reduce((s, x) => s + x.file.size, 0);
    const dirs = new Set();
    picked.forEach(x => {
      const parts = x.rel.split('/');
      for (let i = 1; i < parts.length; i++) dirs.add(parts.slice(0, i).join('/'));
    });
    summary.hidden = false;
    summary.innerHTML = `<span>已选择 <b>${picked.length}</b> 项${dirs.size ? ` · <b>${dirs.size}</b> 个目录` : ''}</span>
      <span>合计 ${esc(fmtSize(total))} · 剩余配额 ${esc(fmtSize(remain))}</span>`;
    const shown = picked.slice(0, 60).map((x, i) =>
      `<div class="upload-item" data-ui="${i}"><span class="u-name" title="${esc(x.rel)}">${esc(x.rel)}</span>
        <span class="u-size">${esc(fmtSize(x.file.size))}</span><span class="u-status">待上传</span></div>`).join('');
    list.hidden = false;
    list.innerHTML = shown + (picked.length > 60 ? `<div class="upload-item"><span class="u-name">…其余 ${picked.length - 60} 项</span></div>` : '');
    submit.disabled = false;
    submit.textContent = `开始上传（${picked.length} 项）`;
  }
  function setStatus(idx, cls, text) {
    const el = formRef.querySelector('.upload-item[data-ui="' + idx + '"] .u-status');
    if (el) { el.className = 'u-status ' + cls; el.textContent = text; }
  }

  openModal({
    title: '上传', sub: '按原目录结构写入你的独立存储根目录', large: true,
    body: `<div class="upload-mode" role="tablist" aria-label="上传方式">
        <button type="button" class="on" data-umode="file" role="tab" aria-selected="true">上传文件</button>
        <button type="button" data-umode="folder" role="tab" aria-selected="false">上传文件夹</button>
      </div>
      <div class="upload-drop" id="u-drop" tabindex="0" role="button" aria-label="选择上传内容">
        <svg width="30" height="30" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true">
          <path d="M12 16V4m0 0L7 9m5-5l5 5"/><path d="M4 16v3a1 1 0 001 1h14a1 1 0 001-1v-3"/>
        </svg>
        <div class="u-title" id="u-drop-title">拖拽文件到此处，或点击选择</div>
        <div class="u-sub" id="u-drop-sub">支持多选 · 单文件不超过 2 GiB · 最多 500 项</div>
        <input type="file" id="u-picker" class="u-hidden" multiple>
      </div>
      <div class="field"><label for="u-subdir">目标子目录（相对当前目录，可选）</label>
        <input id="u-subdir" class="input" name="subdir" placeholder="留空则上传到当前目录">
        <p class="field-hint">当前目录：<code class="mono">${esc(state.path)}</code></p></div>
      <div id="u-summary" class="upload-summary" hidden></div>
      <div id="u-list" class="upload-list" hidden></div>
      <div id="u-progress" class="upload-progress" hidden>
        <div class="u-label">上传进度</div><progress class="bar" max="1" value="0"></progress>
      </div>
      <label class="field check-row"><input type="checkbox" name="overwrite" value="1"> 覆盖同名文件（不勾选时同名文件会被拒绝）</label>
      ${alertInfo('当前剩余配额', fmtSize(remain) + ' / 总额 ' + fmtSize(usage.quota_bytes))}`,
    submitLabel: '开始上传', ctx,
    onOpen: form => {
      formRef = form;
      const picker = form.querySelector('#u-picker');
      const drop = form.querySelector('#u-drop');
      const title = form.querySelector('#u-drop-title');
      const sub = form.querySelector('#u-drop-sub');
      const submit = form.querySelector('[data-submit]');
      function setMode(m) {
        mode = m; picked = [];
        form.querySelectorAll('[data-umode]').forEach(b => {
          const on = b.dataset.umode === m;
          b.classList.toggle('on', on); b.setAttribute('aria-selected', on ? 'true' : 'false');
        });
        if (m === 'folder') picker.setAttribute('webkitdirectory', '');
        else picker.removeAttribute('webkitdirectory');
        picker.multiple = true; picker.value = '';
        title.textContent = m === 'folder' ? '拖拽文件夹到此处，或点击选择文件夹' : '拖拽文件到此处，或点击选择';
        sub.textContent = m === 'folder' ? '保留原有目录结构 · 单文件不超过 2 GiB · 最多 500 项'
          : '支持多选 · 单文件不超过 2 GiB · 最多 500 项';
        renderList();
      }
      function accept(items) {
        let rejected = 0;
        for (const x of items) {
          const rel = sanitizeRelPath(x.rel);
          if (!rel || x.file.size > MAX_FILE_BYTES) { rejected++; continue; }
          picked.push({ file: x.file, rel });
        }
        if (picked.length > MAX_FILES) { picked = picked.slice(0, MAX_FILES); rejected++; }
        picked.sort((a, b) => a.rel.localeCompare(b.rel));
        if (rejected) toast('已跳过 ' + rejected + ' 项（名称不合法、超过 2 GiB 或超出 500 项上限）', true);
        renderList();
      }
      form.querySelectorAll('[data-umode]').forEach(b => b.onclick = () => setMode(b.dataset.umode));
      drop.onclick = () => picker.click();
      drop.onkeydown = e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); picker.click(); } };
      picker.onchange = () => {
        accept([...picker.files].map(f => ({ file: f, rel: mode === 'folder' ? (f.webkitRelativePath || f.name) : f.name })));
        picker.value = '';
      };
      drop.addEventListener('dragover', e => { e.preventDefault(); drop.classList.add('drag'); });
      drop.addEventListener('dragleave', e => { if (!drop.contains(e.relatedTarget)) drop.classList.remove('drag'); });
      drop.addEventListener('dragend', () => drop.classList.remove('drag'));
      drop.addEventListener('drop', async e => {
        e.preventDefault(); drop.classList.remove('drag');
        const dt = e.dataTransfer;
        if (dt && dt.items && dt.items.length && typeof dt.items[0].webkitGetAsEntry === 'function') {
          const entries = [...dt.items].map(i => i.webkitGetAsEntry()).filter(Boolean);
          if (entries.length) {
            const out = [];
            for (const en of entries) {
              if (en.isFile) out.push({ file: await new Promise((res, rej) => en.file(res, rej)), rel: en.name });
              else if (en.isDirectory) out.push(...await readDirEntry(en, en.name));
            }
            accept(out); return;
          }
        }
        accept([...(dt ? dt.files : [])].map(f => ({ file: f, rel: mode === 'folder' && f.webkitRelativePath ? f.webkitRelativePath : f.name })));
      });
      setMode('file');
    },
    onSubmit: async (fd, form) => {
      if (!picked.length) throw new Error('请先选择要上传的文件或文件夹');
      const subdir = sanitizeRelPath(fd.get('subdir')) || '';
      const overwrite = fd.get('overwrite') ? 'true' : 'false';
      const total = picked.reduce((s, x) => s + x.file.size, 0);
      if (total > remain) {
        const e = makeError('quota exceeded', 413, 'PFS-0413');
        e.size = total; throw e;
      }
      const prog = form.querySelector('#u-progress');
      const bar = prog.querySelector('.bar');
      const label = prog.querySelector('.u-label');
      prog.hidden = false; bar.max = picked.length; bar.value = 0;
      const createdDirs = new Set();
      let okCount = 0, failCount = 0;
      for (let i = 0; i < picked.length; i++) {
        const item = picked[i];
        const segs = [...(subdir ? subdir.split('/') : []), ...item.rel.split('/')];
        label.textContent = `正在上传 ${i + 1} / ${picked.length} · ${item.rel}`;
        setStatus(i, 'run', '上传中');
        try {
          for (let d = 1; d < segs.length; d++) {
            const dir = joinSegments(state.path, segs.slice(0, d));
            if (createdDirs.has(dir)) continue;
            await api('POST', '/files/mkdir', { path: dir }).catch(err => {
              if (err.status === 409) return;
              throw err;
            });
            createdDirs.add(dir);
          }
          const target = joinSegments(state.path, segs);
          let credit = 0;
          if (overwrite === 'true') {
            const existing = await api('GET', '/files/stat?path=' + encodeURIComponent(target))
              .catch(e => { if (e.status === 404) return null; throw e; });
            if (existing && existing.kind === 'file') credit = existing.size_bytes || 0;
          }
          try {
            await api('PUT', '/files/content?path=' + encodeURIComponent(target) + '&overwrite=' + overwrite, item.file);
          } catch (err) {
            if (err.code === 'PFS-0413') { err.size = item.file.size; err.credit = credit; }
            throw err;
          }
          okCount++; setStatus(i, 'ok', '已完成');
        } catch (err) {
          failCount++; setStatus(i, 'err', '失败');
          toast(item.rel + '：' + explainError(err, ctx), true);
        }
        bar.value = i + 1;
      }
      label.textContent = `已完成 ${okCount} / ${picked.length}${failCount ? `，失败 ${failCount}` : ''} · 共 ${fmtSize(total)}`;
      if (okCount) { toast('已上传 ' + okCount + ' 个文件' + (failCount ? `，${failCount} 个失败` : ''), failCount > 0); renderFiles(); }
      if (failCount) return false;
    },
  });
}

/* ---------- 我的文件 ---------- */
async function renderFiles() {
  const load = startLoad(4);
  try {
    const [list, usage] = await Promise.all([
      api('GET', '/files?path=' + encodeURIComponent(state.path) + '&limit=200'),
      api('GET', '/files/usage'),
    ]);
    load.done();
    if (!isCurrent(load.seq)) return;
    state.usage = usage;
    setPageHead('我的文件', state.path === '/' ? '根目录 · 独立存储根目录按 uid 隔离' : state.path,
      '<button class="btn btn-secondary" id="btn-mkdir">新建目录</button><button class="btn btn-primary" id="btn-upload">上传</button>');
    const parts = state.path.split('/').filter(Boolean);
    const crumbs = ['<button data-go="/">根目录</button>'];
    parts.forEach((_, i) => {
      const p = '/' + parts.slice(0, i + 1).join('/');
      crumbs.push('<span class="sep">/</span><button data-go="' + esc(p) + '">' + esc(parts[i]) + '</button>');
    });
    const rows = list.items.map(f => {
      const p = esc(f.path), isDir = f.kind === 'dir';
      const acts = isDir
        ? `<button class="btn btn-ghost btn-sm" data-share="${p}">分享</button><button class="btn btn-danger btn-sm" data-del="${p}" data-dir="1">删除</button>`
        : `<button class="btn btn-ghost btn-sm" data-dl="${p}">下载</button><button class="btn btn-ghost btn-sm" data-share="${p}">分享</button><button class="btn btn-danger btn-sm" data-del="${p}">删除</button>`;
      return `<tr><td data-label="名称">${isDir
        ? `<button class="btn btn-ghost btn-sm" data-open="${p}">▸ ${esc(f.name)}</button>`
        : '<span class="mono-cell">▪</span> ' + esc(f.name)}</td>
        <td data-label="大小" class="right num">${isDir ? '目录' : esc(fmtSize(f.size_bytes))}</td>
        <td data-label="更新时间" class="mono-cell">${esc(fmtDate(f.updated_at))}</td>
        <td data-label="操作" class="right"><div class="row-actions">${acts}</div></td></tr>`;
    }).join('');
    $('#content').innerHTML = `
      <div class="card"><div class="card-head usage-head">
        ${quotaMeter(usage.used_bytes, usage.quota_bytes)}
        <span class="field-hint">共 ${usage.file_count} 个文件</span>
      </div></div>
      <div class="crumb">${crumbs.join('')}</div>
      <div class="card"><div class="card-head"><h2>目录内容</h2><span class="field-hint">${list.items.length} 项</span></div>
        <div class="tbl-wrap"><table class="tbl"><thead><tr><th scope="col">名称</th><th scope="col" class="right">大小</th>
          <th scope="col">更新时间</th><th scope="col" class="right">操作</th></tr></thead>
          <tbody>${rows || '<tr><td colspan="4">' + emptyState('此目录为空', '可上传文件或新建目录，文件将原样存储在你的独立根目录中。') + '</td></tr>'}</tbody></table></div>
      </div>`;
    $$('[data-go]', $('#content')).forEach(b => b.onclick = () => { state.path = b.dataset.go; renderFiles(); });
    $$('[data-open]', $('#content')).forEach(b => b.onclick = () => { state.path = b.dataset.open; renderFiles(); });
    $$('[data-dl]', $('#content')).forEach(b => b.onclick = async () => {
      try { downloadBlob(await api('GET', '/files/content?path=' + encodeURIComponent(b.dataset.dl), undefined, true), b.dataset.dl.split('/').pop()); }
      catch (err) { toast(explainError(err), true); }
    });
    $$('[data-del]', $('#content')).forEach(b => b.onclick = () => {
      const p = b.dataset.del, dir = b.dataset.dir === '1';
      confirmDanger({
        title: dir ? '删除目录 ' + p + '？' : '删除文件 ' + p + '？',
        consequences: dir ? '该目录及其全部内容将被移入回收站，30 天后由系统清理。' : '该文件将被移入回收站，30 天后由系统清理。',
        confirmUsername: state.user.username, confirmLabel: dir ? '删除目录' : '删除文件',
        onConfirm: async () => { await api('DELETE', '/files?path=' + encodeURIComponent(p) + (dir ? '&recursive=true' : '')); toast('已删除'); renderFiles(); },
      });
    });
    $$('[data-share]', $('#content')).forEach(b => b.onclick = () => openShareModal(b.dataset.share));
    $('#btn-mkdir').onclick = () => openModal({
      title: '新建目录', sub: '目录创建在当前路径下',
      body: '<div class="field"><label for="f-dir">目录名或相对路径</label><input id="f-dir" class="input" name="name" required placeholder="例如 docs/2026"></div>',
      submitLabel: '创建目录',
      onSubmit: async fd => {
        await api('POST', '/files/mkdir', { path: joinPath(state.path, fd.get('name').trim()) });
        toast('目录已创建'); renderFiles();
      },
    });
    $('#btn-upload').onclick = () => openUploadModal(usage);
  } catch (err) {
    load.done();
    if (!isCurrent(load.seq)) return;
    $('#content').innerHTML = errorState('文件列表加载失败', explainError(err), err.code || 'PFS-0500',
      '<button class="btn btn-primary" id="btn-retry">重试</button>');
    $('#btn-retry').onclick = () => renderFiles();
  }
}

async function openShareModal(path) {
  const users = await api('GET', '/admin/users?limit=200').catch(() => null);
  const options = users ? users.items.filter(u => u.username !== state.user.username && u.status === 'active')
    .map(u => `<option value="${esc(u.username)}">${esc(u.username)}</option>`).join('') : '';
  openModal({
    title: '创建分享', sub: '仅指定接收者可凭令牌访问',
    body: `<div class="field"><label for="f-spath">目标路径</label><input id="f-spath" class="input" value="${esc(path)}" readonly></div>
      <div class="field"><label for="f-suser">接收者</label>${options
        ? `<select id="f-suser" class="input" name="recipient">${options}</select>`
        : '<input id="f-suser" class="input" name="recipient" required placeholder="用户名">'}</div>
      <div class="field"><label for="f-sttl">有效期（秒，默认 3600）</label><input id="f-sttl" class="input" name="ttl" type="number" min="60" value="3600"></div>`,
    submitLabel: '创建分享',
    onSubmit: async fd => {
      const r = await api('POST', '/shares', {
        path, recipient_username: fd.get('recipient'), expires_in_seconds: Number(fd.get('ttl')) || 3600,
      });
      openModal({
        title: '分享已创建 · 请保存令牌', sub: '服务端只存令牌哈希，关闭后无法再次查看',
        body: `<p>接收者 <strong>${esc(r.recipient.username)}</strong> 需凭以下令牌访问 <code class="mono">${esc(r.target_path)}</code>：</p>
          <div class="token-box">${esc(r.token)}</div><p class="field-hint">有效期至 ${esc(fmtDate(r.expires_at))}（UTC）</p>`,
        submitLabel: '关闭', hideSubmit: true,
        onOpen: form => { $$('[data-close]', form).forEach(b => { b.textContent = '关闭'; }); },
        onSubmit: () => {},
      });
      if (state.tab === 'shares') renderShares();
      return false;
    },
  });
}

async function renderShares() {
  const load = startLoad(5);
  try {
    const [out, inc] = await Promise.all([
      api('GET', '/shares?direction=outgoing&limit=100'),
      api('GET', '/shares?direction=incoming&limit=100'),
    ]);
    load.done();
    if (!isCurrent(load.seq)) return;
    setPageHead('分享管理', '分享令牌按接收者校验，撤销即时生效',
      '<button class="btn btn-primary" id="btn-new-share">新建分享</button>');
    const row = (s, incoming) => `<tr>
      <td data-label="路径" class="mono-cell truncate" title="${esc(s.target_path)}">${esc(s.target_path)}</td>
      <td data-label="对象">${esc(incoming ? '来自 ' + s.recipient : '发给 ' + s.recipient)}</td>
      <td data-label="状态">${s.status === 'active' ? '<span class="badge badge-success"><i class="dot"></i>有效</span>' : '<span class="badge badge-neutral"><i class="dot"></i>已撤销</span>'}</td>
      <td data-label="有效期至" class="mono-cell">${esc(fmtDate(s.expires_at))}</td>
      <td data-label="操作" class="right"><div class="row-actions">
        ${s.target_kind === 'file' ? `<button class="btn btn-ghost btn-sm" data-sdl="${esc(s.target_path)}">下载</button>` : ''}
        ${!incoming && s.status === 'active' ? `<button class="btn btn-danger btn-sm" data-revoke="${s.id}">撤销</button>` : ''}
      </div></td></tr>`;
    $('#content').innerHTML = `
      <div class="card"><div class="card-head"><h2>我发出的分享</h2><span class="field-hint">${out.items.length} 条</span></div>
        <div class="tbl-wrap"><table class="tbl"><thead><tr><th scope="col">路径</th><th scope="col">接收者</th><th scope="col">状态</th>
          <th scope="col">有效期至</th><th scope="col" class="right">操作</th></tr></thead>
          <tbody>${out.items.map(s => row(s, false)).join('') || '<tr><td colspan="5">' + emptyState('暂无发出的分享', '可在「我的文件」中选择文件或目录创建分享。') + '</td></tr>'}</tbody></table></div></div>
      <div class="card"><div class="card-head"><h2>发给我的分享</h2><span class="field-hint">${inc.items.length} 条</span></div>
        <div class="tbl-wrap"><table class="tbl"><thead><tr><th scope="col">路径</th><th scope="col">分享人</th><th scope="col">状态</th>
          <th scope="col">有效期至</th><th scope="col" class="right">操作</th></tr></thead>
          <tbody>${inc.items.map(s => row(s, true)).join('') || '<tr><td colspan="5">' + emptyState('暂无收到的分享', '其他用户分享文件给你后，会显示在这里。') + '</td></tr>'}</tbody></table></div></div>`;
    $('#btn-new-share').onclick = () => openShareModal(state.path === '/' ? '' : state.path);
    $$('[data-revoke]', $('#content')).forEach(b => b.onclick = () => {
      confirmDanger({
        title: '撤销分享？', consequences: '该分享令牌立即失效，接收者无法再访问对应文件或目录。',
        confirmUsername: state.user.username, confirmLabel: '撤销分享',
        onConfirm: async () => { await api('DELETE', '/shares/' + b.dataset.revoke); toast('已撤销'); renderShares(); },
      });
    });
    $$('[data-sdl]', $('#content')).forEach(b => b.onclick = async () => {
      const tok = prompt('请输入接收方分享令牌（仅接收者可凭令牌下载）：');
      if (!tok) return;
      try {
        const blob = await api('GET', '/share/' + encodeURIComponent(tok.trim()) + '/content', undefined, true);
        downloadBlob(blob, b.dataset.sdl.split('/').pop());
      } catch (err) { toast(explainError(err), true); }
    });
  } catch (err) {
    load.done();
    if (!isCurrent(load.seq)) return;
    $('#content').innerHTML = errorState('分享列表加载失败', explainError(err), err.code || 'PFS-0500',
      '<button class="btn btn-primary" id="btn-retry">重试</button>');
    $('#btn-retry').onclick = () => renderShares();
  }
}

/* ---------- 用户管理 ---------- */
async function refreshStats() {
  const s = await api('GET', '/admin/stats');
  state.stats = s;
  const values = {
    users: String(s.users), files: String(s.files),
    total_bytes: fmtSize(s.total_bytes),
    disk_free_bytes: fmtSize(s.disk_free_bytes),
    allocatable_bytes: fmtSize(s.allocatable_bytes),
    pool_bytes: fmtSize(s.pool_bytes),
    allocated_quota_bytes: fmtSize(s.allocated_quota_bytes),
    pool_breakdown: '存储池 ' + fmtSize(s.pool_bytes) + ' − 已分配 ' + fmtSize(s.allocated_quota_bytes),
  };
  for (const [k, v] of Object.entries(values)) {
    $$('#content [data-stat="' + k + '"]').forEach(el => { el.textContent = v; });
  }
}
function filteredUsers() {
  const f = state.userFilter;
  let list = state.users.slice();
  if (f.tab === 'admin') list = list.filter(u => u.role === 'admin');
  else if (f.tab === 'disabled') list = list.filter(u => u.status !== 'active');
  const q = f.q.trim().toLowerCase();
  if (q) {
    list = list.filter(u => u.username.toLowerCase().includes(q) || ('#' + u.id).includes(q) || String(u.uid).includes(q));
  }
  const dir = f.dir === 'asc' ? 1 : -1;
  list.sort((a, b) => {
    const ka = f.sort === 'created_at' ? a.created_at : f.sort === 'quota_bytes' ? a.quota_bytes : f.sort === 'used_bytes' ? a.used_bytes : f.sort === 'uid' ? a.uid : a.username.toLowerCase();
    const kb = f.sort === 'created_at' ? b.created_at : f.sort === 'quota_bytes' ? b.quota_bytes : f.sort === 'used_bytes' ? b.used_bytes : f.sort === 'uid' ? b.uid : b.username.toLowerCase();
    return ka < kb ? -dir : ka > kb ? dir : 0;
  });
  return list;
}
function renderUserTable() {
  const f = state.userFilter;
  const list = filteredUsers();
  const totalPages = Math.max(1, Math.ceil(list.length / PAGE_SIZE));
  if (f.page > totalPages) f.page = totalPages;
  const start = (f.page - 1) * PAGE_SIZE;
  const slice = list.slice(start, start + PAGE_SIZE);
  const sortBtn = (key, label) => `<button data-sort="${key}">${label}${f.sort === key ? (f.dir === 'asc' ? ' ↑' : ' ↓') : ''}</button>`;
  const sortAttr = key => f.sort === key ? (f.dir === 'asc' ? 'ascending' : 'descending') : 'none';
  const rows = slice.map(u => `<tr>
    <td data-label="用户"><div class="user-cell"><span class="avatar">${esc(initials(u.username))}</span>
      <div><b title="${esc(u.username)}">${esc(u.username)}</b><small>#${u.id}</small></div></div></td>
    <td data-label="UID / 服务器目录" class="mono-cell"><div class="uid-cell"><b>${esc(u.uid)}</b>
      <button class="btn btn-ghost btn-sm" data-copy-root="${esc(u.uid)}" title="复制服务器目录路径">复制</button></div>
      <small>/srv/pfs/data/users/${esc(u.uid)}</small></td>
    <td data-label="角色">${badgeRole(u.role)}</td>
    <td data-label="状态">${badgeStatus(u.status)}</td>
    <td data-label="已用 / 配额">${quotaMeter(u.used_bytes, u.quota_bytes)}</td>
    <td data-label="创建时间" class="mono-cell">${esc(fmtDate(u.created_at))}</td>
    <td data-label="操作" class="right"><div class="row-actions">
      <button class="btn btn-ghost btn-sm" data-edit="${u.id}">编辑</button>
      <button class="btn btn-ghost btn-sm" data-pass="${u.id}" data-name="${esc(u.username)}">重置密码</button>
    </div></td></tr>`).join('');
  let body = '';
  if (!state.users.length) {
    body = '<tr><td colspan="7">' + emptyState('还没有用户', '创建第一个用户后，系统会自动为其分配独立存储根目录与配额。',
      '<button class="btn btn-primary" id="empty-create">创建用户</button>') + '</td></tr>';
  } else if (!list.length) {
    const isSearch = !!f.q.trim();
    body = '<tr><td colspan="7">' + emptyState(
      isSearch ? '没有匹配「' + f.q.trim() + '」的用户' : (f.tab === 'disabled' ? '没有已禁用的用户' : '没有管理员'),
      isSearch ? '请检查用户名拼写，或按编号 #id、UID 搜索。' : '当前筛选条件下没有用户。',
      '<button class="btn btn-secondary" id="empty-clear">清除筛选</button>') + '</td></tr>';
  } else {
    body = rows;
  }
  const pager = list.length > PAGE_SIZE ? `<div class="pager">
    <span>第 ${start + 1}–${Math.min(start + PAGE_SIZE, list.length)} 条，共 ${list.length} 位用户 · 本地分页（总数取 stats.users）</span>
    <span class="spacer"></span>
    <button data-page="${f.page - 1}" ${f.page <= 1 ? 'disabled' : ''}>‹</button>
    ${Array.from({ length: totalPages }, (_, i) => `<button data-page="${i + 1}" class="${f.page === i + 1 ? 'on' : ''}">${i + 1}</button>`).join('')}
    <button data-page="${f.page + 1}" ${f.page >= totalPages ? 'disabled' : ''}>›</button>
  </div>` : '';
  $('#user-table').innerHTML = `<div class="tbl-wrap"><table class="tbl">
    <thead><tr><th scope="col" aria-sort="${sortAttr('username')}">${sortBtn('username', '用户')}</th>
      <th scope="col" aria-sort="${sortAttr('uid')}">${sortBtn('uid', 'UID / 服务器目录')}</th>
      <th scope="col">角色</th><th scope="col">状态</th>
      <th scope="col" aria-sort="${sortAttr('used_bytes')}">${sortBtn('used_bytes', '已用 / 配额')}</th>
      <th scope="col" aria-sort="${sortAttr('created_at')}">${sortBtn('created_at', '创建时间')}</th>
      <th scope="col" class="right">操作</th></tr></thead><tbody>${body}</tbody></table></div>${pager}`;
  $$('#user-table [data-sort]').forEach(b => b.onclick = () => {
    const key = b.dataset.sort;
    if (f.sort === key) f.dir = f.dir === 'asc' ? 'desc' : 'asc';
    else { f.sort = key; f.dir = 'asc'; }
    renderUserTable();
  });
  $$('#user-table [data-page]').forEach(b => b.onclick = () => { f.page = Number(b.dataset.page); renderUserTable(); });
  $$('#user-table [data-copy-root]').forEach(b => b.onclick = () => {
    const p = '/srv/pfs/data/users/' + b.dataset.copyRoot;
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(p).then(() => toast('已复制服务器目录：' + p)).catch(() => toast('服务器目录：' + p));
    } else toast('服务器目录：' + p);
  });
  $$('#user-table [data-edit]').forEach(b => b.onclick = () => openUserDrawer(Number(b.dataset.edit)));
  $$('#user-table [data-pass]').forEach(b => b.onclick = () => openResetPasswordModal(Number(b.dataset.pass), b.dataset.name));
  const ec = $('#empty-create'); if (ec) ec.onclick = () => openCreateUserModal();
  const cl = $('#empty-clear'); if (cl) cl.onclick = () => { f.q = ''; f.tab = 'all'; f.page = 1; renderUsers(); };
}
async function renderUsers() {
  const load = startLoad(6);
  try {
    const [users, stats] = await Promise.all([
      api('GET', '/admin/users?limit=200'),
      api('GET', '/admin/stats'),
    ]);
    load.done();
    if (!isCurrent(load.seq)) return;
    state.users = users.items || []; state.stats = stats;
    const admins = state.users.filter(u => u.role === 'admin').length;
    const disabled = state.users.filter(u => u.status !== 'active').length;
    setPageHead('用户管理', `共 ${stats.users} 位用户 · ${admins} 位管理员 · ${disabled} 位已禁用`,
      '<button class="btn btn-primary" id="btn-add-user">创建用户</button>');
    const f = state.userFilter;
    $('#content').innerHTML = `
      <div class="stat-grid">
        <div class="stat"><div class="k">用户总数</div><div class="v" data-stat="users">${stats.users}</div>
          <div class="d">${admins} 位管理员 · ${disabled} 位已禁用</div></div>
        <div class="stat"><div class="k">已用总容量</div><div class="v" data-stat="total_bytes">${esc(fmtSize(stats.total_bytes))}</div>
          <div class="d">配额合计 <span data-stat="allocated_quota_bytes">${esc(fmtSize(stats.allocated_quota_bytes))}</span></div></div>
        <div class="stat"><div class="k">文件总数</div><div class="v" data-stat="files">${stats.files}</div>
          <div class="d">按用户独立目录统计</div></div>
        <div class="stat"><div class="k">磁盘剩余</div><div class="v" data-stat="disk_free_bytes">${esc(fmtSize(stats.disk_free_bytes))}</div>
          <div class="d">实际可用空间 · 每 5 秒刷新，磁盘不足时上传将被拒绝</div></div>
      </div>
      <div class="card"><div class="card-head"><h2>存储池与配额</h2>
        <span class="field-hint">配额总和不得超过存储池 · 可分配空间不为负</span></div>
        <div class="panel-pad"><div class="pool-grid">
          <div class="pool-item"><div class="k">存储池容量</div><div class="v" data-stat="pool_bytes">${esc(fmtSize(stats.pool_bytes))}</div>
            <div class="d">数据目录所在卷总容量</div></div>
          <div class="pool-item"><div class="k">已分配配额</div><div class="v" data-stat="allocated_quota_bytes">${esc(fmtSize(stats.allocated_quota_bytes))}</div>
            <div class="d">全部用户配额之和</div></div>
          <div class="pool-item"><div class="k">可分配空间</div><div class="v" data-stat="allocatable_bytes">${esc(fmtSize(stats.allocatable_bytes))}</div>
            <div class="d" data-stat="pool_breakdown">存储池 ${esc(fmtSize(stats.pool_bytes))} − 已分配 ${esc(fmtSize(stats.allocated_quota_bytes))}</div></div>
        </div></div></div>
      <div class="card"><div class="card-head">
        <div class="tabs" id="user-tabs">
          <button data-ftab="all" class="${f.tab === 'all' ? 'on' : ''}">全部用户 ${state.users.length}</button>
          <button data-ftab="admin" class="${f.tab === 'admin' ? 'on' : ''}">管理员 ${admins}</button>
          <button data-ftab="disabled" class="${f.tab === 'disabled' ? 'on' : ''}">已禁用 ${disabled}</button>
        </div>
      </div>
        <div class="card-head sep-top">
          <div class="search"><svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="11" cy="11" r="7"/><path d="M20 20l-4-4"/></svg>
            <input id="user-search" class="input" type="search" placeholder="搜索用户名、#id 或 UID" value="${esc(f.q)}" aria-label="搜索用户"></div>
          <button class="btn btn-secondary btn-sm" id="btn-export-users">导出全部 CSV</button>
        </div>
        <div id="user-table"></div>
      </div>`;
    $('#btn-add-user').onclick = () => openCreateUserModal();
    $$('#user-tabs [data-ftab]').forEach(b => b.onclick = () => {
      f.tab = b.dataset.ftab; f.page = 1; renderUsers();
    });
    $('#user-search').addEventListener('input', e => { f.q = e.target.value; f.page = 1; renderUserTable(); });
    $('#btn-export-users').onclick = () => {
      const all = state.users;
      downloadCsv('pfs-users.csv', ['id', 'username', 'uid', 'role', 'status', 'used_bytes', 'quota_bytes', 'created_at'],
        all.map(u => [u.id, u.username, u.uid, u.role, u.status, u.used_bytes, u.quota_bytes, u.created_at]));
    };
    renderUserTable();
    if (state.statsTimer) clearInterval(state.statsTimer);
    state.statsTimer = setInterval(() => {
      if (state.tab === 'users') refreshStats().catch(() => {});
    }, 5000);
  } catch (err) {
    load.done();
    if (!isCurrent(load.seq)) return;
    $('#content').innerHTML = errorState('用户列表加载失败', explainError(err), err.code || 'PFS-0500',
      '<button class="btn btn-primary" id="btn-retry">重试</button>');
    $('#btn-retry').onclick = () => renderUsers();
  }
}
function openCreateUserModal() {
  const stats = state.stats;
  openModal({
    title: '创建用户', sub: '创建后自动分配独立存储根目录与配额', large: true,
    body: `<div class="field"><label for="f-uname">用户名</label><input id="f-uname" class="input" name="username" required placeholder="唯一，不区分大小写；admin 为保留名"></div>
      <div class="field"><label for="f-upass">初始密码</label><input id="f-upass" class="input" name="password" type="password" required minlength="10" placeholder="至少 10 位，且不能为纯数字"></div>
      <div class="field"><label for="f-urole">角色</label><select id="f-urole" class="input" name="role"><option value="user">user</option><option value="admin">admin</option></select></div>
      ${quotaFields(10 * 1024 ** 3, stats ? Math.max(0, stats.allocatable_bytes) : null)}
      ${alertInfo('配额调整即时生效', '修改后下一次上传即按新配额判定，无需重启服务，已有文件不受影响。')}`,
    submitLabel: '创建用户',
    onSubmit: async fd => {
      const alloc = stats ? Math.max(0, stats.allocatable_bytes) : null;
      await api('POST', '/admin/users', {
        username: fd.get('username').trim(), password: fd.get('password'), role: fd.get('role'),
        quota_bytes: quotaToBytes(fd, alloc),
      });
      toast('用户已创建'); renderUsers();
    },
  });
}
function openResetPasswordModal(userId, name) {
  openModal({
    title: '重置密码 · ' + name, sub: '重置后旧密码与旧令牌立即失效',
    body: `<div class="field"><label for="f-npass">新密码</label><input id="f-npass" class="input" name="password" type="password" required minlength="10" placeholder="至少 10 位，且不能为纯数字"></div>
      <p class="field-hint">操作将写入审计日志。</p>`,
    submitLabel: '保存密码',
    onSubmit: async fd => { await api('POST', '/admin/users/' + userId + '/password', { new_password: fd.get('password') }); toast('密码已重置'); },
  });
}
function openUserDrawer(userId) {
  const u = state.users.find(x => x.id === userId);
  if (!u) return;
  const stats = state.stats;
  const pct = u.quota_bytes > 0 ? u.used_bytes / u.quota_bytes * 100 : 0;
  const maxQuota = stats ? stats.allocatable_bytes + u.quota_bytes : null;
  const warn = pct >= 80 ? `<div class="alert alert-warn"><div><b>${pct >= 100 ? '配额已满' : '配额即将用尽'}</b>
    已用 ${esc(fmtSize(u.used_bytes))} / ${esc(fmtSize(u.quota_bytes))}（${Math.round(pct)}%）。调整后下一次上传即生效。</div></div>`
    : alertInfo('配额调整即时生效', '修改后下一次上传即按新配额判定，无需重启服务，已有文件不受影响。');
  openDrawer({
    title: u.username, sub: `#${u.id} · UID ${u.uid} · 创建于 ${fmtDate(u.created_at)}`,
    body: `${warn}
      <p class="field-hint">服务器目录：<code class="mono">/srv/pfs/data/users/${esc(u.uid)}</code>（权限 0700，仅该 UID 进程可访问）</p>
      <div class="field"><label for="d-role">角色</label>
        <select id="d-role" class="input" name="role"><option value="user"${u.role === 'user' ? ' selected' : ''}>user</option>
          <option value="admin"${u.role === 'admin' ? ' selected' : ''}>admin</option></select>
        <p class="field-hint">变更后该用户下一次请求即按新角色鉴权；降级管理员需二次确认。</p></div>
      ${quotaFields(u.quota_bytes, maxQuota, '新配额低于已用量时允许保存，但会禁止新上传')}
      <div class="field"><label>账号状态</label>
        <div class="status-row"><button type="button" class="switch ${u.status === 'active' ? 'on' : ''}" id="d-status-switch" aria-label="切换账号状态"><i></i></button>
          <b id="d-status-text">${u.status === 'active' ? '启用' : '已禁用'}</b></div>
        <p class="field-hint">禁用后立即无法登录，现有令牌失效；其创建的分享全部撤销，文件保留 30 天。</p></div>
      <div class="field"><label>重置密码</label>
        <button type="button" class="btn btn-secondary" id="d-reset-pass">发送重置</button>
        <p class="field-hint">重置后旧密码与旧令牌立即失效，操作写入审计日志。</p></div>
      <div class="danger-zone"><h5>危险操作</h5>
        <button type="button" class="btn btn-danger" id="d-delete">删除用户 ${esc(u.username)}</button>
        <p class="field-hint">默认仅禁用账号并保留文件；物理删除将不可恢复。</p></div>`,
    submitLabel: '保存更改',
    onOpen: form => {
      const sw = form.querySelector('#d-status-switch');
      const txt = form.querySelector('#d-status-text');
      sw.onclick = () => {
        const next = u.status === 'active' ? 'disabled' : 'active';
        if (next === 'disabled') {
          confirmDanger({
            title: '禁用用户 ' + u.username + '？',
            sub: 'DELETE 默认行为是禁用（status = disabled），可用 PATCH 重新启用。',
            consequences: '该用户立即无法登录，现有令牌全部失效；其创建的全部分享全部撤销；文件保留 30 天。',
            confirmUsername: u.username, confirmLabel: '禁用用户',
            onConfirm: async () => { await api('PATCH', '/admin/users/' + u.id, { status: 'disabled' }); toast('已禁用'); renderUsers(); },
          });
        } else {
          api('PATCH', '/admin/users/' + u.id, { status: 'active' })
            .then(() => { toast('已启用'); renderUsers(); })
            .catch(err => toast(explainError(err), true));
        }
      };
      form.querySelector('#d-reset-pass').onclick = () => openResetPasswordModal(u.id, u.username);
      form.querySelector('#d-delete').onclick = () => confirmDanger({
        title: '删除用户 ' + u.username + '？',
        sub: '默认仅禁用账号并保留文件 30 天。',
        consequences: '该用户将立即无法登录，现有令牌与分享全部失效。若勾选物理删除，用户目录与元数据将被永久移除且不可恢复。',
        body: '<label class="field check-row"><input type="checkbox" name="purge" value="1"> 同时物理删除用户目录与元数据（不可恢复）</label>',
        confirmUsername: u.username, confirmLabel: '确认删除',
        onConfirm: async fd => {
          await api('DELETE', '/admin/users/' + u.id + (fd.get('purge') ? '?purge=true' : ''));
          toast('用户已删除'); renderUsers();
        },
      });
    },
    onSubmit: async fd => {
      const role = fd.get('role');
      const bytes = quotaToBytes(fd, maxQuota);
      if (role === 'user' && u.role === 'admin') {
        confirmDanger({
          title: '降级管理员 ' + u.username + '？',
          consequences: '该用户将立即失去管理控制台权限，下一次请求即按 user 角色鉴权。系统至少保留一名管理员。',
          confirmUsername: u.username, confirmLabel: '确认降级',
          onConfirm: async () => {
            await api('PATCH', '/admin/users/' + u.id, { role: 'user', quota_bytes: bytes });
            toast('角色与配额已更新'); renderUsers();
          },
        });
        return false;
      }
      await api('PATCH', '/admin/users/' + u.id, { role, quota_bytes: bytes });
      toast('已保存'); renderUsers();
    },
  });
}

/* ---------- 审计日志 ---------- */
async function fetchAuditPage(cursor) {
  return api('GET', '/admin/audit?limit=200' + (cursor ? '&cursor=' + encodeURIComponent(cursor) : ''));
}
function flattenAudit() {
  return state.auditPages.flatMap(p => p.items);
}
function filteredAudit() {
  const f = state.auditFilter;
  return flattenAudit().filter(a => {
    if (f.action && a.action !== f.action) return false;
    if (f.result && a.result !== f.result) return false;
    if (f.days) {
      const t = Date.parse(String(a.created_at || '').replace(' ', 'T') + 'Z');
      if (Number.isFinite(t) && Date.now() - t > Number(f.days) * 86400000) return false;
    }
    return true;
  });
}
async function refreshAudit() {
  try {
    const d = await fetchAuditPage('');
    if (state.tab !== 'audit') return;
    const items = (d.items || []).slice().reverse();
    if (state.auditPages.length) state.auditPages[0] = { items, cursor: d.next_cursor || '' };
    else state.auditPages = [{ items, cursor: d.next_cursor || '' }];
    state.auditPageIdx = 0;
    renderAuditView();
  } catch { /* 自动刷新失败不打断页面 */ }
}
function renderAuditView() {
  const f = state.auditFilter;
  const list = filteredAudit();
  const actions = Array.from(new Set(flattenAudit().map(a => a.action))).sort();
  const security = a => a.result !== 'ok' || /drop_privilege|denied|failed|error/i.test(a.action);
  const rows = list.map(a => `<tr${security(a) ? ' class="security-event"' : ''}>
    <td data-label="时间" class="mono-cell">${esc(fmtDate(a.created_at))}${String(a.created_at || '').length > 16 ? esc(String(a.created_at).slice(16)) : ''}</td>
    <td data-label="操作者">${esc(a.actor_id ? '#' + a.actor_id : 'system')}</td>
    <td data-label="动作" class="mono-cell">${esc(a.action)}</td>
    <td data-label="目标" class="mono-cell truncate" title="${esc(a.target || '')}">${esc(a.target || '—')}</td>
    <td data-label="结果">${badgeResult(a.result)}</td>
    <td data-label="来源 IP" class="mono-cell">${esc(a.ip || '—')}</td>
    <td data-label="详情" class="mono-cell truncate" title="${esc(a.detail || '')}">${esc(a.detail || '')}</td>
  </tr>`).join('');
  const page = state.auditPages[state.auditPageIdx];
  $('#audit-table').innerHTML = `<div class="tbl-wrap"><table class="tbl">
    <thead><tr><th scope="col">时间</th><th scope="col">操作者</th><th scope="col">动作</th><th scope="col">目标</th>
      <th scope="col">结果</th><th scope="col">来源 IP</th><th scope="col">详情</th></tr></thead>
    <tbody>${rows || '<tr><td colspan="7">' + emptyState('暂无匹配记录', '调整筛选条件或稍后刷新查看新记录。') + '</td></tr>'}</tbody></table></div>
    <div class="card-head"><span class="field-hint">已加载 ${flattenAudit().length} 条 · 游标分页，不提供总数</span>
      <div class="pager right">
        <button id="audit-prev" ${state.auditPageIdx <= 0 ? 'disabled' : ''}>‹ 上一页</button>
        <button id="audit-next" ${!page?.cursor ? 'disabled' : ''}>下一页 ›</button>
      </div></div>`;
  $('#audit-prev').onclick = () => { if (state.auditPageIdx > 0) { state.auditPageIdx--; renderAuditView(); } };
  $('#audit-next').onclick = () => loadNextAuditPage();
}
async function loadNextAuditPage() {
  const page = state.auditPages[state.auditPageIdx];
  if (!page?.cursor) return;
  try {
    const d = await fetchAuditPage(page.cursor);
    const items = (d.items || []).slice().reverse();
    if (!items.length && !d.next_cursor) return;
    state.auditPages = state.auditPages.slice(0, state.auditPageIdx + 1);
    state.auditPages.push({ items, cursor: d.next_cursor || '' });
    state.auditPageIdx++;
    renderAuditView();
  } catch (err) { toast(explainError(err), true); }
}
async function renderAudit() {
  const load = startLoad(7);
  try {
    const d = await fetchAuditPage('');
    load.done();
    if (!isCurrent(load.seq)) return;
    state.auditPages = [{ items: (d.items || []).slice().reverse(), cursor: d.next_cursor || '' }];
    state.auditPageIdx = 0;
    setPageHead('审计日志', '记录用户创建、配额变更、分享创建与撤销、上传下载',
      '<button class="btn btn-secondary" id="btn-export-audit">导出已加载</button>');
    const actions = Array.from(new Set(state.auditPages[0].items.map(a => a.action))).sort();
    $('#content').innerHTML = `
      <div class="card"><div class="card-head flush">
        <div class="toolbar" id="audit-filters">
          <select class="input" id="af-action" aria-label="动作筛选"><option value="">全部动作</option>
            ${actions.map(a => `<option value="${esc(a)}">${esc(a)}</option>`).join('')}</select>
          <select class="input" id="af-result" aria-label="结果筛选"><option value="">全部结果（仅筛选已加载）</option>
            <option value="ok">ok</option><option value="denied">denied</option><option value="error">error</option></select>
          <select class="input" id="af-days" aria-label="时间筛选"><option value="">全部时间</option>
            <option value="7">最近 7 天</option><option value="1">最近 24 小时</option></select>
          <span class="field-hint">每 5 秒自动刷新 · 最新在前</span>
        </div>
      </div><div id="audit-table"></div></div>`;
    $('#btn-export-audit').onclick = () => {
      const list = filteredAudit();
      downloadCsv('pfs-audit-loaded.csv', ['created_at', 'actor_id', 'action', 'target', 'result', 'ip', 'detail'],
        list.map(a => [a.created_at, a.actor_id, a.action, a.target, a.result, a.ip, a.detail]));
    };
    $('#af-action').onchange = e => { state.auditFilter.action = e.target.value; renderAuditView(); };
    $('#af-result').onchange = e => { state.auditFilter.result = e.target.value; renderAuditView(); };
    $('#af-days').onchange = e => { state.auditFilter.days = e.target.value; renderAuditView(); };
    renderAuditView();
  } catch (err) {
    load.done();
    if (!isCurrent(load.seq)) return;
    $('#content').innerHTML = errorState('审计日志加载失败', explainError(err), err.code || 'PFS-0500',
      '<button class="btn btn-primary" id="btn-retry">重试</button>');
    $('#btn-retry').onclick = () => renderAudit();
  }
}

/* ---------- 系统状态 ---------- */
async function renderStatus() {
  const load = startLoad(4);
  try {
    const [ready, stats] = await Promise.all([fetchReady(), api('GET', '/admin/stats')]);
    load.done();
    if (!isCurrent(load.seq)) return;
    setPageHead('系统状态', '数据库、数据目录与存储池实时态势',
      '<button class="btn btn-secondary" id="btn-refresh-status">刷新</button>');
    const lowDisk = stats.disk_free_bytes < 1024 ** 3;
    $('#content').innerHTML = `
      ${ready.ok ? alertInfo('服务就绪', '数据库可写，数据目录可访问，/readyz 返回 ' + ready.status) :
        `<div class="alert alert-danger"><div><b>服务不可用（${ready.status}）</b>数据库或数据目录异常，请检查 pfs 服务状态。</div></div>`}
      ${lowDisk ? `<div class="alert alert-warn"><div><b>磁盘空间不足</b>剩余 ${esc(fmtSize(stats.disk_free_bytes))}，低于 1 GiB 阈值时上传将被拒绝。</div></div>` : ''}
      <div class="stat-grid">
        <div class="stat"><div class="k">用户总数</div><div class="v">${stats.users}</div><div class="d">已登记账号</div></div>
        <div class="stat"><div class="k">文件总数</div><div class="v">${stats.files}</div><div class="d">已用 ${esc(fmtSize(stats.total_bytes))}</div></div>
        <div class="stat"><div class="k">磁盘剩余</div><div class="v">${esc(fmtSize(stats.disk_free_bytes))}</div><div class="d">实际可用空间</div></div>
        <div class="stat"><div class="k">可分配空间</div><div class="v">${esc(fmtSize(stats.allocatable_bytes))}</div>
          <div class="d">存储池 ${esc(fmtSize(stats.pool_bytes))} − 已分配 ${esc(fmtSize(stats.allocated_quota_bytes))}</div></div>
      </div>
      <div class="card"><div class="card-head"><h2>运行时检查</h2></div>
        <div class="tbl-wrap"><table class="tbl"><thead><tr><th scope="col">检查项</th><th scope="col">结果</th><th scope="col">说明</th></tr></thead>
          <tbody>
            <tr><td data-label="检查项">/readyz</td><td data-label="结果">${badgeResult(ready.ok ? 'ok' : 'error')}</td>
              <td data-label="说明" class="mono-cell">${esc(JSON.stringify(ready.data))}</td></tr>
            <tr><td data-label="检查项">配额池上限</td><td data-label="结果">${badgeResult(stats.allocatable_bytes >= 0 ? 'ok' : 'error')}</td>
              <td data-label="说明" class="mono-cell">已分配 ${esc(fmtSize(stats.allocated_quota_bytes))} / 存储池 ${esc(fmtSize(stats.pool_bytes))}</td></tr>
            <tr><td data-label="检查项">磁盘剩余阈值</td><td data-label="结果">${badgeResult(lowDisk ? 'denied' : 'ok')}</td>
              <td data-label="说明" class="mono-cell">最小保留 1 GiB</td></tr>
          </tbody></table></div></div>`;
    $('#btn-refresh-status').onclick = () => renderStatus();
  } catch (err) {
    load.done();
    if (!isCurrent(load.seq)) return;
    $('#content').innerHTML = errorState('系统状态加载失败', explainError(err), err.code || 'PFS-0500',
      '<button class="btn btn-primary" id="btn-retry">重试</button>');
    $('#btn-retry').onclick = () => renderStatus();
  }
}

boot();
