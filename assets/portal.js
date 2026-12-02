const el = (id) => document.getElementById(id);
const labels = { watch: '观影记录', account: '115 账号' };
const clean = (text) => String(text ?? '').replace(/[&<>"']/g, (char) => ({
  '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
})[char]);
let view = 'watch';
let qrGeneration = 0;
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
  el('qr-cancel').hidden = true;
}

function renderAccount(profile) {
  account = profile.account;
  el('portal-user').textContent = profile.username + ' · ' + profile.server;
  el('account-pill').textContent = account ? '已绑定' : '未绑定';
  el('account-pill').className = account ? 'pill on' : 'pill';
  el('account-status').textContent = account ? account.cookie_hint : '用 115 App 扫码，将自己的账号用于播放。';
  el('qr-cid').value = account?.target_cid ?? '0';
  el('unbind').hidden = !account;
}

async function refreshProfile() {
  const profile = await api('/me');
  renderAccount(profile);
}

async function showLogin() {
  stopQr();
  el('portal-shell').hidden = true;
  el('login-view').hidden = false;
  el('login-pass').value = '';
  try {
    const { servers } = await api('/servers');
    el('login-server').replaceChildren(...servers.map((server) => new Option(server.name, server.port)));
    el('login-submit').disabled = !servers.length;
    feedback('login-error', servers.length ? '' : '暂无可登录的服务器，请联系管理员。');
  } catch (error) {
    feedback('login-error', error.message);
  }
}

async function enter() {
  await refreshProfile();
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
  el('watch-refresh').disabled = true;
  try {
    const data = await api('/watch');
    el('watch-summary').innerHTML = [['累计观看', duration(data.watched)], ['播放次数', data.sessions]].map(([label, value]) =>
      `<div class="card stat"><div><div class="k">${clean(label)}</div><div class="v">${clean(value)}</div></div></div>`).join('');
    const days = Array.from({ length: 7 }, (_, index) => {
      const day = new Date();
      day.setDate(day.getDate() - 6 + index);
      const amount = data.recent.filter((item) => dayKey(new Date(item.started_at)) === dayKey(day))
        .reduce((total, item) => total + item.watched, 0);
      return { label: new Intl.DateTimeFormat('zh-CN', { month: 'numeric', day: 'numeric' }).format(day), amount };
    });
    const peak = Math.max(1, ...days.map(({ amount }) => amount));
    el('watch-chart').innerHTML = days.map(({ label, amount }) =>
      `<div class="watch-bar"><span>${clean(label)}</span><div class="watch-track" aria-hidden="true"><span style="width:${amount * 100 / peak}%"></span></div><span class="watch-duration tabular">${Math.round(amount / 60)} 分</span></div>`).join('');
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
    await enter();
  } catch (error) { feedback('login-error', error.message); }
  finally { el('login-submit').disabled = false; }
};
el('portal-nav').onclick = (event) => {
  const button = event.target.closest('button[data-view]');
  if (button) navigate(button.dataset.view);
};
el('watch-refresh').onclick = loadWatch;
el('logout').onclick = async () => {
  try { await api('/logout', { method: 'POST' }); await showLogin(); }
  catch (error) { feedback('portal-error', error.message); }
};
el('portal-theme').onclick = () => theme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark');
el('qr-cancel').onclick = () => { stopQr(); el('qr-status').textContent = ''; };
el('qr-form').onsubmit = async (event) => {
  event.preventDefault();
  stopQr();
  const generation = qrGeneration;
  el('qr-start').disabled = true;
  el('qr-status').textContent = '正在获取二维码…';
  try {
    const reply = await api('/115/qr', { method: 'POST', body: JSON.stringify({ target_cid: el('qr-cid').value }) });
    if (generation !== qrGeneration) return;
    el('qr-image').src = 'data:image/png;base64,' + reply.image;
    el('qr-status').textContent = '请在 115 App 中扫码并确认。';
    el('qr-box').hidden = false;
    el('qr-cancel').hidden = false;
    qrTimer = setTimeout(() => pollQr(generation, Date.now() + reply.expires_in * 1000), 2300);
  } catch (error) { if (generation === qrGeneration) el('qr-status').textContent = error.message; }
  finally { el('qr-start').disabled = false; }
};
async function pollQr(generation, deadline) {
  if (generation !== qrGeneration) return;
  if (Date.now() >= deadline) {
    stopQr();
    el('qr-status').textContent = '二维码已过期，请重新获取。';
    return;
  }
  try {
    const reply = await api('/115/qr/poll', { method: 'POST' });
    if (generation !== qrGeneration) return;
    if (reply.status === 'saved') {
      stopQr();
      await refreshProfile();
      el('qr-status').textContent = '已保存 115 播放账号。';
      return;
    }
    if (reply.status === 'expired') return pollQr(generation, 0);
    qrTimer = setTimeout(() => pollQr(generation, deadline), 2300);
  } catch (error) {
    if (generation !== qrGeneration) return;
    el('qr-status').textContent = error.message;
    if ([409, 429, 502].includes(error.status)) qrTimer = setTimeout(() => pollQr(generation, deadline), 3000);
    else stopQr();
  }
}
el('unbind').onclick = async () => {
  if (!window.confirm('解除此 115 播放账号的绑定？')) return;
  try {
    await api('/115', { method: 'DELETE' }); stopQr(); await refreshProfile();
    el('qr-status').textContent = '已解除绑定。';
  } catch (error) { el('qr-status').textContent = error.message; }
};

theme(localStorage.getItem('pley302_theme') || (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'));
enter().catch(showLogin);
