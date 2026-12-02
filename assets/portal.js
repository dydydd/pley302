const el = (id) => document.getElementById(id);
const labels = { watch: '观影记录', account: '115 账号', catalog: '求片', requests: '我的求片' };
const clean = (text) => String(text ?? '').replace(/[&<>"']/g, (char) => ({
  '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
})[char]);
let view = 'watch';
let qrGeneration = 0;
let sessionVersion = 0;
let qrTimer;
let account;

async function api(path, options = {}) {
  const response = await fetch('/api/portal' + path, {
    ...options,
    headers: { 'Content-Type': 'application/json', ...options.headers },
    cache: 'no-store',
  });
  const body = response.status === 204 ? {} : await response.json().catch(() => ({}));
  if (!response.ok) {
    throw Object.assign(new Error(body.error || '请求失败，请稍后重试'), { status: response.status });
  }
  return body;
}

function feedback(id, message) {
  el(id).textContent = message || '';
  el(id).hidden = !message;
}

function theme(value) {
  document.documentElement.dataset.theme = value;
  localStorage.setItem('pley302_theme', value);
}

function stopQr() {
  qrGeneration++;
  clearTimeout(qrTimer);
  el('qr-box').hidden = true;
  el('qr-image').removeAttribute('src');
  el('folder-picker').hidden = true;
  el('folder-path').replaceChildren();
  el('folder-list').replaceChildren();
  folderRevision = null;
  setFolderBusy(false);
}

function renderAccount(profile) {
  account = profile.account;
  el('portal-user').textContent = profile.username + ' · ' + profile.server;
  el('account-pill').textContent = account ? '已绑定' : '未绑定';
  el('account-pill').className = account ? 'pill on' : 'pill';
  el('account-status').textContent = account ? '播放目录 · ' + account.folder : '选择 115 登录端，扫码绑定你的播放账号。';
  el('qr-start').textContent = account ? '重新扫码' : '扫码绑定';
  el('folder-open').hidden = !account;
  el('unbind').hidden = !account;
}

async function refreshProfile() {
  const profile = await api('/me');
  renderAccount(profile);
}

async function showLogin() {
  sessionVersion++;
  stopQr();
  for (const id of ['watch-summary', 'watch-chart', 'watch-recent', 'catalog-results', 'my-requests-list']) el(id).replaceChildren();
  submitted.clear();
  requestPage = 1;
  catalog = { tab: 'trending', q: '', page: 1 };
  el('portal-shell').hidden = true;
  el('login-view').hidden = false;
  el('login-pass').value = '';
  el('login-submit').disabled = true;
  const previous = el('login-server').value;
  try {
    const { servers, local_login } = await api('/servers');
    const options = servers.map((server) => new Option(server.name, server.port));
    if (local_login) options.push(new Option('本地账号', '0'));
    el('login-server').replaceChildren(...options);
    if (options.some((option) => option.value === previous)) el('login-server').value = previous;
    el('login-submit').disabled = !options.length;
    feedback('login-error', options.length ? '' : '暂无可登录的账号来源，请联系管理员。');
  } catch (error) {
    feedback('login-error', error.message);
  }
}

async function enter(afterLogin = false) {
  const profile = await api('/me');
  const home = profile.role === 'admin' && (afterLogin || !profile.media || location.pathname === '/')
    ? '/admin' : '/portal';
  if (location.pathname !== home) {
    return location.replace(home);
  }
  renderAccount(profile);
  el('portal-admin').hidden = profile.role !== 'admin';
  el('login-view').hidden = true;
  el('portal-shell').hidden = false;
  await navigate('watch');
}

async function navigate(next) {
  view = next;
  el('portal-title').textContent = labels[next];
  for (const button of el('portal-nav').querySelectorAll('button')) {
    if (button.dataset.view === next) button.setAttribute('aria-current', 'page');
    else button.removeAttribute('aria-current');
  }
  for (const page of document.querySelectorAll('[data-page]')) page.classList.toggle('active', page.dataset.page === view);
  feedback('portal-error', '');
  if (next === 'watch') await loadWatch();
  if (next === 'catalog') await loadCatalog();
  if (next === 'requests') await loadRequests();
}

function duration(seconds) {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds % 3600 / 60);
  if (hours) return hours + ' 小时 ' + minutes + ' 分';
  if (minutes) return minutes + ' 分 ' + seconds % 60 + ' 秒';
  return seconds + ' 秒';
}
function dayKey(date) {
  return new Intl.DateTimeFormat('en-CA', { year: 'numeric', month: '2-digit', day: '2-digit' }).format(date);
}

async function loadWatch() {
  const session = sessionVersion;
  el('watch-refresh').disabled = true;
  try {
    const data = await api('/watch');
    if (session !== sessionVersion) return;
    el('watch-summary').innerHTML = [['累计观看', duration(data.watched)], ['播放次数', data.sessions]].map(([label, value]) =>
      `<div class="card stat"><div><div class="k">${clean(label)}</div><div class="v">${clean(value)}</div></div></div>`).join('');
    const days = Array.from({ length: 7 }, (_, index) => {
      const day = new Date();
      day.setDate(day.getDate() - 6 + index);
      const amount = data.weekly.filter(([start]) => dayKey(new Date(start)) === dayKey(day))
        .reduce((total, [, watched]) => total + watched, 0);
      return { label: new Intl.DateTimeFormat('zh-CN', { month: 'numeric', day: 'numeric' }).format(day), amount };
    });
    const peak = Math.max(1, ...days.map(({ amount }) => amount));
    el('watch-chart').innerHTML = days.map(({ label, amount }) =>
      `<div class="watch-bar"><span>${clean(label)}</span><div class="watch-track" aria-hidden="true"><span style="width:${amount * 100 / peak}%"></span></div><span class="watch-duration tabular">${amount >= 60 ? Math.round(amount / 60) + ' 分' : amount + ' 秒'}</span></div>`).join('');
    el('watch-recent').innerHTML = data.recent.length
      ? `<table><thead><tr><th>片名</th><th>播放时间</th><th>观看时长</th></tr></thead><tbody>${
        data.recent.map((item) => `<tr><td>${clean(item.title || '媒体 ' + item.item_id)}${item.series ? `<div class="soft">${clean(item.series)}</div>` : ''}</td>
          <td>${clean(new Date(item.started_at).toLocaleString())}</td><td class="tabular">${clean(duration(item.watched))}</td></tr>`).join('')
      }</tbody></table>`
      : '<div class="empty">还没有观影记录。通过对应的 pley302 播放地址看片后，记录会显示在这里。</div>';
  } catch (error) {
    if (error.status === 401) await showLogin();
    else feedback('portal-error', error.message);
  } finally { el('watch-refresh').disabled = false; }
}

el('login').onsubmit = async (event) => {
  event.preventDefault();
  el('login-submit').disabled = true;
  feedback('login-error', '');
  try {
    await api('/login', { method: 'POST', body: JSON.stringify({
      server: Number(el('login-server').value),
      username: el('login-user').value,
      password: el('login-pass').value,
    }) });
    el('login-pass').value = '';
    await enter(true);
  } catch (error) { feedback('login-error', error.message); }
  finally { el('login-submit').disabled = false; }
};
el('portal-nav').onclick = (event) => {
  const button = event.target.closest('button[data-view]');
  if (button) navigate(button.dataset.view);
};
el('watch-refresh').onclick = loadWatch;
el('logout').onclick = async () => {
  try { await api('/logout', { method: 'POST' }); location.replace('/'); }
  catch (error) { feedback('portal-error', error.message); }
};
el('portal-theme').onclick = () => theme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark');
let folderRevision = null;

function cancelBinding() {
  stopQr();
  el('qr-status').textContent = '';
  el(account ? 'folder-open' : 'qr-start').focus();
}
el('qr-cancel').onclick = cancelBinding;
el('folder-cancel').onclick = cancelBinding;

el('qr-platform').onchange = () => {
  if (!el('qr-box').hidden) {
    stopQr();
    el('qr-status').textContent = '已切换登录端，请重新获取二维码。';
  }
};

el('qr-start').onclick = async () => {
  stopQr();
  const generation = qrGeneration;
  const select = el('qr-platform');
  const platform = select.value;
  const label = select.selectedOptions[0].textContent;
  select.disabled = true;
  el('qr-start').disabled = true;
  el('qr-status').textContent = '正在获取二维码…';
  try {
    const reply = await api('/115/qr?' + new URLSearchParams({ platform }), { method: 'POST' });
    if (generation !== qrGeneration) return;
    el('qr-image').src = 'data:image/png;base64,' + reply.image;
    el('qr-image').alt = label + '登录二维码';
    el('qr-status').textContent = '请用 115 App 的「扫一扫」扫描二维码，并确认「' + label + '」登录。';
    el('qr-box').hidden = false;
    const deadline = Date.now() + reply.expires_in * 1000;
    qrTimer = setTimeout(() => pollQr(generation, deadline, reply.attempt), 2300);
  } catch (error) { if (generation === qrGeneration) el('qr-status').textContent = error.message; }
  finally {
    select.disabled = false;
    el('qr-start').disabled = false;
  }
};

async function pollQr(generation, deadline, attempt) {
  if (generation !== qrGeneration) return;
  if (Date.now() >= deadline) {
    stopQr();
    el('qr-status').textContent = '二维码已过期，请重新获取。';
    return;
  }
  try {
    const reply = await api('/115/qr/poll?' + new URLSearchParams({ attempt }), { method: 'POST' });
    if (generation !== qrGeneration) return;
    if (reply.status === 'choose_folder') {
      el('qr-box').hidden = true;
      el('qr-image').removeAttribute('src');
      return showFolders();
    }
    if (reply.status === 'expired') return pollQr(generation, 0, attempt);
    qrTimer = setTimeout(() => pollQr(generation, deadline, attempt), 2300);
  } catch (error) {
    if (generation !== qrGeneration) return;
    el('qr-status').textContent = error.message;
    if ([409, 429, 502].includes(error.status)) qrTimer = setTimeout(() => pollQr(generation, deadline, attempt), 3000);
    else stopQr();
  }
}

el('folder-open').onclick = async () => {
  stopQr();
  const generation = qrGeneration;
  el('folder-open').disabled = true;
  try {
    await api('/115/folders/open', { method: 'POST' });
    if (generation === qrGeneration) await showFolders();
  } catch (error) { if (generation === qrGeneration) el('qr-status').textContent = error.message; }
  finally { el('folder-open').disabled = false; }
};

function setFolderBusy(busy) {
  el('folder-list').setAttribute('aria-busy', String(busy));
  el('folder-save').disabled = busy || !folderRevision;
  el('folder-cancel').disabled = busy;
  for (const button of el('folder-picker').querySelectorAll('[data-folder-step], .folder-retry')) {
    button.disabled = busy;
  }
}

async function showFolders() {
  el('folder-picker').hidden = false;
  el('folder-title').focus();
  await loadFolders();
}

const folderIcon = '<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.6" aria-hidden="true"><path d="M3 18V6a1 1 0 0 1 1-1h6l2 2h8a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1Z"/></svg>';

function renderFolders(result) {
  folderRevision = result.revision;
  el('folder-path').innerHTML = result.path.map((name, index) => index === result.path.length - 1
    ? `<span aria-current="location">${clean(name)}</span>`
    : `<button class="btn ghost" type="button" data-folder-step="ancestor" data-index="${index}">${clean(name)}</button><span aria-hidden="true">/</span>`
  ).join('');
  el('folder-list').innerHTML = result.folders.length
    ? result.folders.map((name, index) => `<button class="folder-row" type="button" data-folder-step="child" data-index="${index}">${folderIcon}<span>${clean(name)}</span><span aria-hidden="true">›</span></button>`).join('')
    : '<p class="empty">这里没有子目录。可以使用当前目录。</p>';
}

async function loadFolders(step) {
  const generation = qrGeneration;
  setFolderBusy(true);
  el('qr-status').textContent = '正在读取网盘目录…';
  try {
    const result = await api('/115/folders', step ? {
      method: 'POST',
      body: JSON.stringify({ revision: folderRevision, ...step }),
    } : {});
    if (generation !== qrGeneration) return;
    renderFolders(result);
    el('qr-status').textContent = '';
    if (step) el('folder-title').focus();
  } catch (error) {
    if (generation !== qrGeneration) return;
    if (error.status === 401) return showLogin();
    el('qr-status').textContent = error.message;
    if (error.status === 410) stopQr();
    else if (error.status === 409 || !folderRevision) {
      folderRevision = null;
      el('folder-list').innerHTML = '<button class="btn folder-retry" type="button">重试读取目录</button>';
    }
  } finally { if (generation === qrGeneration) setFolderBusy(false); }
}

el('folder-picker').onclick = (event) => {
  if (event.target.closest('.folder-retry')) return loadFolders();
  const button = event.target.closest('[data-folder-step]');
  if (button) loadFolders({ kind: button.dataset.folderStep, index: Number(button.dataset.index) });
};

el('folder-save').onclick = async () => {
  if (!folderRevision) return;
  const generation = qrGeneration;
  setFolderBusy(true);
  try {
    await api('/115/folders/save', {
      method: 'POST',
      body: JSON.stringify({ revision: folderRevision }),
    });
    if (generation !== qrGeneration) return;
    stopQr();
    await refreshProfile();
    el('qr-status').textContent = '已保存播放目录。';
    el('folder-open').focus();
  } catch (error) {
    if (error.status === 401) return showLogin();
    if (error.status === 409) return loadFolders();
    if (error.status === 410) stopQr();
    el('qr-status').textContent = error.message;
  } finally { if (generation === qrGeneration) setFolderBusy(false); }
};
el('unbind').onclick = async () => {
  if (!window.confirm('解除此 115 播放账号的绑定？')) return;
  try {
    await api('/115', { method: 'DELETE' }); stopQr(); await refreshProfile();
    el('qr-status').textContent = '已解除绑定。';
  } catch (error) { el('qr-status').textContent = error.message; }
};

const statuses = { pending: '待处理', approved: '已通过', rejected: '未通过', fulfilled: '已完成' };
const requestKey = (kind, id) => kind + ':' + id;
const submitted = new Set();
let catalog = { tab: 'trending', q: '', page: 1 };
let catalogVersion = 0;
let requestPage = 1;

function poster(item) {
  return item.poster
    ? `<img loading="lazy" src="${clean(item.poster)}" alt="" referrerpolicy="no-referrer">`
    : '<span class="poster-fallback">暂无海报</span>';
}

async function loadCatalog() {
  const version = ++catalogVersion;
  const mode = catalog.tab;
  el('catalog-pages').hidden = true;
  for (const button of el('catalog-tabs').querySelectorAll('[data-tab]')) {
    const selected = mode === button.dataset.tab;
    button.classList.toggle('primary', selected);
    button.setAttribute('aria-pressed', String(selected));
  }
  el('catalog-results').innerHTML = '<p class="empty catalog-state">正在载入片单…</p>';
  try {
    const params = new URLSearchParams({ tab: mode, page: catalog.page, q: catalog.q });
    const data = await api('/catalog?' + params);
    if (version !== catalogVersion || view !== 'catalog') return;
    el('catalog-results').innerHTML = data.items.length
      ? data.items.map((item) => `<article class="card poster-card">
          <div class="poster-image">${poster(item)}</div>
          <div class="poster-info">
            <h2 title="${clean(item.title)}">${clean(item.title)}</h2>
            <div class="section-note">${item.kind === 'tv' ? '电视剧' : '电影'}${item.year ? ' · ' + clean(item.year) : ''}</div>
            <button class="btn" type="button" data-tmdb="${item.id}" data-kind="${clean(item.kind)}" ${
              submitted.has(requestKey(item.kind, item.id)) ? 'disabled>已提交' : '>求片'
            }</button>
          </div>
        </article>`).join('')
      : '<p class="empty catalog-state">暂无匹配的电影或电视剧。</p>';
    el('catalog-pages').hidden = data.pages <= 1;
    el('catalog-page').textContent = data.page + ' / ' + data.pages;
    el('catalog-prev').disabled = data.page <= 1;
    el('catalog-next').disabled = data.page >= data.pages;
  } catch (error) {
    if (version !== catalogVersion || view !== 'catalog') return;
    if (error.status === 401) return showLogin();
    el('catalog-results').innerHTML = `<p class="empty catalog-state">${clean(error.message)}</p>`;
  }
}
el('catalog-tabs').onclick = (event) => {
  const tab = event.target.closest('[data-tab]')?.dataset.tab;
  if (tab) {
    catalog = { tab, q: '', page: 1 };
    el('catalog-query').value = '';
    loadCatalog();
  }
};
el('catalog-search').onsubmit = (event) => {
  event.preventDefault();
  const q = el('catalog-query').value.trim();
  if (!q) return;
  catalog = { tab: 'search', q, page: 1 };
  loadCatalog();
};
el('catalog-prev').onclick = () => { catalog.page--; loadCatalog(); };
el('catalog-next').onclick = () => { catalog.page++; loadCatalog(); };
el('catalog-results').onclick = async (event) => {
  const button = event.target.closest('button[data-tmdb]');
  if (!button || button.disabled) return;
  const { kind, tmdb } = button.dataset;
  feedback('portal-error', '');
  button.disabled = true;
  button.textContent = '提交中…';
  try {
    await api('/requests', { method: 'POST', body: JSON.stringify({ kind, tmdb_id: Number(tmdb) }) });
    submitted.add(requestKey(kind, tmdb));
    button.textContent = '已提交';
  } catch (error) {
    button.textContent = '求片';
    button.disabled = false;
    feedback('portal-error', error.message);
  }
};
async function loadRequests() {
  const session = sessionVersion;
  el('my-requests-refresh').disabled = true;
  try {
    const data = await api('/requests?page=' + requestPage);
    if (session !== sessionVersion) return;
    for (const item of data.items) submitted.add(requestKey(item.kind, item.tmdb_id));
    const pages = Math.max(1, Math.ceil(data.total / 30));
    el('my-requests-pages').hidden = pages <= 1;
    el('my-requests-page').textContent = data.page + ' / ' + pages;
    el('my-requests-prev').disabled = data.page <= 1;
    el('my-requests-next').disabled = data.page >= pages;
    el('my-requests-list').innerHTML = data.items.length
      ? data.items.map((item) => `<article class="request-row">
          <div class="request-poster">${poster(item)}</div>
          <div><strong>${clean(item.title)}</strong>
          <div class="section-note">${clean(new Date(item.created_at).toLocaleString())}</div>
          ${item.note ? `<div class="section-note">${clean(item.note)}</div>` : ''}</div>
          <span class="pill ${item.status === 'fulfilled' ? 'on' : ''}">${clean(statuses[item.status])}</span>
        </article>`).join('')
      : '<div class="empty">还没有求片记录。</div>';
  } catch (error) {
    if (error.status === 401) await showLogin();
    else feedback('portal-error', error.message);
  } finally { el('my-requests-refresh').disabled = false; }
}
el('my-requests-refresh').onclick = loadRequests;
el('my-requests-prev').onclick = () => { requestPage--; loadRequests(); };
el('my-requests-next').onclick = () => { requestPage++; loadRequests(); };

localStorage.removeItem('pley302_token');
theme(localStorage.getItem('pley302_theme') || (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'));
enter().catch(showLogin);
