const el = (id) => document.getElementById(id);
const state = { token: localStorage.getItem("pley302_token") || "", settings: null, health: null, cache: null, page: "overview", editing: -1, filter: "" };
let editingUser = null;
let userEditTrigger = null;
const TITLES = { overview: "概览", activity: "观影统计", requests: "求片管理", logs: "实时日志", servers: "服务器", p115: "115 网盘", cache: "直链缓存", settings: "设置" };
const ICON = {
  server: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M4 1h16a1 1 0 011 1v6a1 1 0 01-1 1H4a1 1 0 01-1-1V2a1 1 0 011-1zm0 9h16a1 1 0 011 1v6a1 1 0 01-1 1H4a1 1 0 01-1-1v-6a1 1 0 011-1zm14 2a1.5 1.5 0 100 3 1.5 1.5 0 000-3zM4 19h16a1 1 0 011 1v2a1 1 0 01-1 1H4a1 1 0 01-1-1v-2a1 1 0 011-1z"/></svg>',
  bolt: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M13 2L4.5 13.5H11l-1 8.5L19 10h-6.5L13 2z"/></svg>',
  cloud: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M6.5 20a4.5 4.5 0 01-.42-8.98A6 6 0 0117.8 9.2 4.4 4.4 0 0118 17.9V18a2 2 0 010 4H6.5z"/></svg>',
  tag: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M12 2l9 5v10l-9 5-9-5V7l9-5zm0 3.3L6 8.6v6.8l6 3.3 6-3.3V8.6l-6-3.3z"/></svg>',
  theme: '<svg viewBox="0 0 24 24" fill="currentColor"><path d="M12 3a9 9 0 109 9 7 7 0 01-9-9z"/></svg>',
};

function esc(text) {
  return String(text == null ? "" : text).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
}
function toast(message, kind = "") {
  const node = document.createElement("div");
  node.className = "toast " + kind;
  node.textContent = message;
  el("toasts").appendChild(node);
  setTimeout(() => node.remove(), kind === "bad" ? 7000 : 3500);
}
function askConfirm(text) {
  return new Promise((resolve) => {
    el("ask-text").textContent = text;
    el("ask").hidden = false;
    const close = (answer) => { el("ask").hidden = true; el("ask-yes").onclick = null; el("ask-no").onclick = null; resolve(answer); };
    el("ask-yes").onclick = () => close(true);
    el("ask-no").onclick = () => close(false);
  });
}
async function api(path, options = {}) {
  const response = await fetch(path, {
    ...options,
    headers: { "Content-Type": "application/json", ...(options.headers || {}), Authorization: "Bearer " + state.token },
  });
  if (response.status === 401) { lock(); throw new Error("令牌不对"); }
  const body = await response.json().catch(() => ({}));
  if (!response.ok || body.success === false) throw new Error(body.error || body.detail || ("HTTP " + response.status));
  return body;
}
function shortPath(url) {
  const path = String(url || "").split("?")[0].split("#")[0];
  const parts = path.split("/").filter(Boolean);
  if (parts.length >= 2 && ["videos", "audio", "items"].includes(parts[0].toLowerCase())) {
    return parts[0].toLowerCase() + " · " + decodeURIComponent(parts[1]);
  }
  if (parts.length <= 2) return path;
  return "…/" + decodeURIComponent(parts.slice(-2).join("/"));
}
function ago(seconds) {
  if (seconds < 60) return Math.round(seconds) + " 秒";
  if (seconds < 3600) return Math.round(seconds / 60) + " 分";
  return Math.round(seconds / 3600) + " 小时";
}

/* -- gate ------------------------------------------------------------- */
function lock() {
  el("shell").hidden = true;
  el("gate").hidden = false;
}
async function unlock(token) {
  state.token = token;
  localStorage.setItem("pley302_token", token);
  await Promise.all([loadHealth(), loadSettings()]);
  el("gate").hidden = true;
  el("shell").hidden = false;
  el("gate-hint").textContent = "令牌只存在这台浏览器里。";
}

/* -- data ------------------------------------------------------------- */
async function loadHealth() {
  try {
    const body = await api("/api/v1/health");
    state.health = body.data;
    el("version").textContent = "v" + body.data.version;
    const chip = el("status-chip");
    chip.className = "chip ok";
    el("status-text").textContent = "运行中 · " + (body.data.servers || []).length + " 台服务器";
  } catch (error) {
    const chip = el("status-chip");
    chip.className = "chip bad";
    el("status-text").textContent = error.message;
  }
}
async function loadSettings() {
  const body = await api("/api/v1/settings");
  state.settings = body.data;
  renderSettings();
  renderServers();
  renderUserAccounts();
  renderOverview();
}
async function loadCache() {
  const body = await api("/api/v1/reverse/cache/url_cache");
  state.cache = body.data;
  renderCache();
  renderOverview();
}
async function reloadAll() {
  try {
    await Promise.all([loadHealth(), loadSettings(), loadCache()]);
    toast("已刷新", "ok");
  } catch (error) { toast(error.message, "bad"); }
}

/* -- renders ---------------------------------------------------------- */
function renderStats() {
  const servers = (state.health && state.health.servers) || [];
  const entries = Object.keys((state.cache && state.cache.cache) || {}).length;
  const cookieOk = state.settings && state.settings.p115 && state.settings.p115.cookie_set;
  const cards = [
    { k: "监听端口", v: servers.map((s) => s.proxy_port).join(" / ") || "—", i: ICON.server },
    { k: "直链缓存", v: String(entries), i: ICON.bolt },
    { k: "115 账号", v: cookieOk ? "已配置" : "未配置", i: ICON.cloud },
    { k: "版本", v: "v" + ((state.health && state.health.version) || "—"), i: ICON.tag },
  ];
  el("stats").innerHTML = cards.map((card) => `<div class="card stat"><div class="ico">${card.i}</div><div><div class="v">${esc(card.v)}</div><div class="k">${esc(card.k)}</div></div></div>`).join("");
}
function renderOverview() {
  renderStats();
  const servers = (state.health && state.health.servers) || [];
  el("srv-count").textContent = servers.length ? servers.length + " 台" : "";
  el("overview-servers").innerHTML = servers.length
    ? servers.map((s) => `<div class="rowline" style="justify-content:space-between;padding:6px 0;border-bottom:1px solid var(--line)">
        <div><b>${esc(s.name)}</b><div class="soft mono">${esc(s.host)} → :${esc(s.proxy_port)}</div></div>
        <div class="rowline"><span class="pill on">运行中</span><span class="soft">${esc(s.redirects)} 条直链</span></div></div>`).join("")
    : '<div class="empty">还没有启用中的服务器</div>';

  const entries = Object.entries((state.cache && state.cache.cache) || {}).slice(0, 5);
  el("cache-count").textContent = state.cache ? Object.keys(state.cache.cache || {}).length + " 条" : "";
  el("overview-cache").innerHTML = entries.length
    ? entries.map(([, e]) => `<div style="padding:6px 0;border-bottom:1px solid var(--line)">
        <div class="mono" style="font-size:12px">${esc(shortPath(e.original_url))}</div>
        <div class="soft">${esc(e.user_agent || "—")} → ${esc((e.redirect_url || "").split("/")[2] || "")}</div></div>`).join("")
    : '<div class="empty">暂无缓存</div>';
}
function renderServers() {
  const servers = (state.settings && state.settings.emby_servers) || [];
  el("servers").innerHTML = servers.length
    ? servers.map((item, index) => `<div class="card">
        <div class="srv-head">
          <div class="ico"><svg viewBox="0 0 24 24" fill="currentColor"><path d="M4 1h16a1 1 0 011 1v6a1 1 0 01-1 1H4a1 1 0 01-1-1V2a1 1 0 011-1zm0 9h16a1 1 0 011 1v6a1 1 0 01-1 1H4a1 1 0 01-1-1v-6a1 1 0 011-1zm12 2a1.5 1.5 0 100 3 1.5 1.5 0 000-3z"/></svg></div>
          <div><b>${esc(item.name || "未命名")}</b><div class="soft mono">${esc(item.host)} → :${esc(item.proxy_port)}</div></div>
          <span class="spacer"></span>
          <span class="pill ${item.switch ? "on" : "off"}">${item.switch ? "启用" : "停用"}</span>
        </div>
        <div class="srv-body">
          <div class="kv"><span>路径替换</span><span>${(item.filepath_mapping || "").split("\n").filter(Boolean).length} 条</span></div>
          <div class="kv"><span>strm 目录</span><span class="mono">${esc((item.library_roots || "").split("\n").filter(Boolean)[0] || "—")}</span></div>
          <div class="kv"><span>公网地址</span><span class="mono">${esc(item.public_address || "—")}</span></div>
        </div>
        <div class="srv-foot">
          <button class="btn" data-edit="${index}">编辑</button>
          <button class="btn danger" data-remove="${index}">删除</button>
          <span class="spacer" style="flex:1"></span>
          <button class="btn ghost" data-toggle="${index}">${item.switch ? "停用" : "启用"}</button>
        </div>
      </div>`).join("")
    : '<div class="card"><div class="empty">还没有服务器，点上面的「添加服务器」。</div></div>';
}
function renderSettings() {
  const s = (state.settings && state.settings.server) || {};
  const p = (state.settings && state.settings.p115) || {};
  el("tmdb-state").textContent = state.settings?.tmdb_token_set ? "已配置" : "尚未配置，求片片单需要 TMDB 令牌。";
  for (const key of ["url_reuse_seconds", "url_share_limit", "file_id_ttl", "relist_guard_seconds", "redirect_cache_ttl", "mediasources_cache_ttl", "file_id_cache_file"]) {
    if (el(key)) el(key).value = s[key] ?? "";
  }
  for (const key of ["prefetch", "verify_redirect", "rewrite_cors_js"]) {
    if (el(key)) el(key).checked = Boolean(s[key]);
  }
  if (el("ua")) el("ua").value = p.user_agent || "";
  if (el("api")) el("api").value = p.api || "web";
  el("cookie-hint").textContent = p.cookie_hint || "还没有配置";
  el("cookie-state").textContent = p.cookie_set ? "已配置" : "未配置";
  el("cookie-state").className = "pill " + (p.cookie_set ? "on" : "off");
  const rapid = p.rapid_upload || {};
  el("rapid-enabled").checked = Boolean(rapid.enabled);
  el("rapid-target-cid").value = rapid.target_cid ?? "0";
  el("rapid-cookie-hint").textContent = rapid.cookie_hint || "还没有配置";
  el("rapid-cookie-state").textContent = rapid.cookie_set ? "已配置" : "未配置";
  el("rapid-cookie-state").className = "pill " + (rapid.cookie_set ? "on" : "off");
}
function selectedUserServer() {
  return state.settings?.emby_servers[Number(el("user-115-server").value)];
}
function renderUserAccounts() {
  const servers = state.settings?.emby_servers || [];
  const select = el("user-115-server");
  const selected = Number(select.value);
  select.innerHTML = servers.map((server, i) =>
    '<option value="' + i + '">' + esc(server.name || "Emby/Pley") + ' · ' + esc(server.proxy_port) + '</option>'
  ).join("");
  select.value = String(servers[selected] ? selected : 0);
  const server = selectedUserServer();
  const accounts = [
    ...Object.entries(server?.user_115_by_name || {}).map(([key, account]) => ({ key, account, legacy: false })),
    ...Object.entries(server?.user_115 || {}).map(([key, account]) => ({ key, account, legacy: true })),
  ];
  const privateMode = server?.user_115_by_name != null || server?.user_115 != null;
  el("user-115-mode").textContent = privateMode ? accounts.length + " 个绑定 · 按用户" : "共用设置";
  el("user-115-mode").className = "pill" + (privateMode ? " on" : "");
  el("user-115-add").disabled = !server;
  el("user-115-global").hidden = !privateMode || accounts.length > 0;
  const filter = el("user-115-filter").value.trim().toLowerCase();
  const shown = accounts.filter(({ key, account, legacy }) =>
    (!legacy && key.toLowerCase().includes(filter)) || (account.name || "").toLowerCase().includes(filter)
  );
  el("user-115-list").innerHTML = shown.length
    ? `<table><thead><tr><th>用户名</th><th>115 账号</th><th>目标目录 ID</th><th>操作</th></tr></thead><tbody>${
        shown.map(({ key, account, legacy }) => `<tr>
          <td>${esc(legacy ? (account.name || "旧绑定") : key)}${!legacy && account.name ? `<div class="soft">${esc(account.name)}</div>` : ""}</td>
          <td>${esc(account.cookie_hint || (account.cookie ? "待保存" : "—"))}</td>
          <td><code>${esc(account.target_cid ?? "0")}</code></td>
          <td><button class="btn" data-user-edit="${esc(key)}" data-legacy="${legacy}">${legacy ? "改绑用户名" : "编辑"}</button>
              <button class="btn ghost" data-user-remove="${esc(key)}" data-legacy="${legacy}">移除</button></td>
        </tr>`).join("")
      }</tbody></table>`
    : '<div class="empty">' + (accounts.length ? "没有匹配的用户" : "添加用户后，播放时会使用该用户的 115 Cookie。") + '</div>';
}
function renderCache() {
  const data = (state.cache && state.cache.cache) || {};
  const ttl = (state.cache && state.cache.cache_expire) || 900;
  const now = Date.now() / 1000;
  const filter = state.filter.trim().toLowerCase();
  const entries = Object.entries(data).filter(([, e]) =>
    !filter || (e.original_url || "").toLowerCase().includes(filter) || (e.user_agent || "").toLowerCase().includes(filter));
  if (!entries.length) {
    el("cache").innerHTML = '<div class="empty">' + (filter ? "没有匹配的条目" : "暂无缓存") + "</div>";
    return;
  }
  el("cache").innerHTML = `<table><thead><tr><th>文件</th><th>播放器</th><th>目标</th><th>剩余</th><th></th></tr></thead><tbody>${
    entries.map(([key, e]) => `<tr>
      <td><code>${esc(e.original_url)}</code></td>
      <td>${esc(e.user_agent || "—")}<div class="soft mono">${esc((e.device_id || "").slice(0, 8) || "—")}</div></td>
      <td><code>${esc((e.redirect_url || "").split("/")[2] || "")}</code></td>
      <td>${ago(Math.max(0, ttl - (now - e.timestamp)))}</td>
      <td><button class="btn ghost" data-cache-key="${esc(key)}">清除</button></td>
    </tr>`).join("")
  }</tbody></table>`;
}

/* -- editor ----------------------------------------------------------- */
function openEditor(index) {
  const item = state.settings.emby_servers[index];
  state.editing = index;
  el("editor-title").textContent = index < 0 ? "添加服务器" : "编辑服务器";
  el("f-name").value = item.name || "";
  el("f-host").value = item.host || "";
  el("f-port").value = item.proxy_port || 8098;
  el("f-public").value = item.public_address || "";
  el("f-map").value = item.filepath_mapping || "";
  el("f-local").value = item.local_filepath || "";
  el("f-direct").value = item.direct_path || "";
  el("f-roots").value = item.library_roots || "";
  el("f-switch").checked = Boolean(item.switch);
  el("editor").hidden = false;
}
function closeEditor() { el("editor").hidden = true; state.editing = -1; }
function saveEditor() {
  const item = {
    name: el("f-name").value.trim() || "emby",
    host: el("f-host").value.trim(),
    proxy_port: Number(el("f-port").value || 0),
    public_address: el("f-public").value.trim(),
    filepath_mapping: el("f-map").value,
    local_filepath: el("f-local").value,
    direct_path: el("f-direct").value,
    library_roots: el("f-roots").value,
    user_115: state.settings.emby_servers[state.editing]?.user_115 ?? null,
    user_115_by_name: state.settings.emby_servers[state.editing]?.user_115_by_name ?? null,
    switch: el("f-switch").checked,
  };
  if (state.editing < 0) state.settings.emby_servers.push(item);
  else state.settings.emby_servers[state.editing] = item;
  closeEditor();
  renderServers();
  renderUserAccounts();
}

function editUser(key, legacy = false) {
  const server = selectedUserServer();
  const account = key === null ? undefined : (legacy ? server.user_115 : server.user_115_by_name)?.[key];
  editingUser = key === null ? null : { key, legacy, account };
  userEditTrigger = document.activeElement;
  el("user-115-title").textContent = legacy ? "改绑用户名" : key === null ? "添加用户绑定" : "编辑用户绑定";
  el("user-115-username").value = legacy ? "" : key ?? "";
  el("user-115-username").readOnly = key !== null && !legacy;
  el("user-115-name").value = account?.name || "";
  el("user-115-cookie").value = "";
  el("user-115-cookie").required = !account?.cookie_set && !account?.cookie;
  el("user-115-cookie-hint").textContent = account?.cookie_hint || (account?.cookie ? "已填写，留空保留本次修改" : "");
  el("user-115-cid").value = account?.target_cid ?? "0";
  el("user-115-error").hidden = true;
  el("user-115-test-result").textContent = "";
  el("user-115-editor").hidden = false;
  el(key === null || legacy ? "user-115-username" : "user-115-name").focus();
}
function closeUserEditor() {
  el("user-115-editor").hidden = true;
  el("user-115-cookie").value = "";
  userEditTrigger?.focus();
}
function normalizedUsername(name) {
  return name.trim().replace(/[A-Z]/g, (letter) => letter.toLowerCase());
}
el("user-115-form").onsubmit = (event) => {
  event.preventDefault();
  const server = selectedUserServer();
  const username = el("user-115-username").value.trim();
  const previous = server.user_115_by_name || {};
  const duplicate = Object.keys(previous).some((key) =>
    (editingUser?.legacy || key !== editingUser?.key) && normalizedUsername(key) === normalizedUsername(username)
  );
  if (!username || /\p{Cc}/u.test(username) || duplicate) {
    el("user-115-error").textContent = duplicate ? "该用户名已绑定，请编辑已有记录。" : "填写有效的 Emby/Pley 登录用户名。";
    el("user-115-error").hidden = false;
    return;
  }
  const saved = editingUser?.account || {};
  server.user_115_by_name = { ...previous, [username]: {
    ...saved,
    name: el("user-115-name").value.trim(),
    target_cid: el("user-115-cid").value.trim(),
    cookie: el("user-115-cookie").value.trim() || saved.cookie || "",
  }};
  if (editingUser?.legacy) {
    server.user_115_by_name[username].from_legacy_user = editingUser.key;
    delete server.user_115[editingUser.key];
    if (!Object.keys(server.user_115).length) server.user_115 = null;
  }
  closeUserEditor();
  renderUserAccounts();
};

/* -- save ------------------------------------------------------------- */
async function saveSettings() {
  const newAdminToken = el("admin-token").value.trim();
  const payload = {
    tmdb_token: el("tmdb-token").value.trim(),
    server: {
      admin_token: newAdminToken,
      url_reuse_seconds: Number(el("url_reuse_seconds").value || 0),
      url_share_limit: Number(el("url_share_limit").value || 1),
      file_id_ttl: Number(el("file_id_ttl").value || 0),
      relist_guard_seconds: Number(el("relist_guard_seconds").value || 0),
      redirect_cache_ttl: Number(el("redirect_cache_ttl").value || 0),
      mediasources_cache_ttl: Number(el("mediasources_cache_ttl").value || 0),
      file_id_cache_file: el("file_id_cache_file").value.trim(),
      prefetch: el("prefetch").checked,
      verify_redirect: el("verify_redirect").checked,
      rewrite_cors_js: el("rewrite_cors_js").checked,
    },
    p115: {
      cookie: el("cookie").value.trim(),
      user_agent: el("ua").value.trim(),
      api: el("api").value,
      rapid_upload: {
        cookie: el("rapid-cookie").value.trim(),
        target_cid: el("rapid-target-cid").value.trim(),
        enabled: el("rapid-enabled").checked,
      },
    },
    emby_servers: state.settings.emby_servers,
  };
  try {
    const body = await api("/api/v1/settings", { method: "POST", body: JSON.stringify(payload) });
    el("cookie").value = "";
    el("rapid-cookie").value = "";
    el("tmdb-token").value = "";
    el("admin-token").value = "";
    if (newAdminToken) {
      state.token = newAdminToken;
      localStorage.setItem("pley302_token", newAdminToken);
    }
    toast("已保存，监听端口: " + ((body.data.ports || []).join(", ") || "—") + (body.data.admin_port_changed ? "（管理端口改动需重启）" : ""), "ok");
    await Promise.all([loadSettings(), loadHealth()]);
  } catch (error) { toast("保存失败: " + error.message, "bad"); }
}

/* -- events ----------------------------------------------------------- */
el("nav").addEventListener("click", (event) => {
  const button = event.target.closest("button[data-view]");
  if (!button) return;
  state.page = button.dataset.view;
  for (const item of el("nav").querySelectorAll("button")) {
    if (item === button) item.setAttribute("aria-current", "page");
    else item.removeAttribute("aria-current");
  }
  for (const view of document.querySelectorAll(".view")) view.classList.toggle("active", view.dataset.page === state.page);
  el("page-title").textContent = TITLES[state.page] || "";
  el("save-top").hidden = !["servers", "p115", "settings"].includes(state.page);
  if (state.page === "activity") loadActivity();
  if (state.page === "requests") loadAdminRequests();
  if (state.page === "logs") startLogs();
  else stopLogs();
  if (state.page === "cache") loadCache();
  if (state.page === "overview") { loadHealth(); loadCache(); }
});
el("servers").addEventListener("click", (event) => {
  const target = event.target.closest("button");
  if (!target) return;
  const edit = target.dataset.edit, remove = target.dataset.remove, toggle = target.dataset.toggle;
  if (edit !== undefined) openEditor(Number(edit));
  if (toggle !== undefined) {
    const index = Number(toggle);
    state.settings.emby_servers[index].switch = !state.settings.emby_servers[index].switch;
    renderServers();
  }
  if (remove !== undefined) {
    const index = Number(remove);
    askConfirm("删除服务器「" + (state.settings.emby_servers[index].name || "未命名") + "」？").then((yes) => {
      if (!yes) return;
      state.settings.emby_servers.splice(index, 1);
      renderServers();
      renderUserAccounts();
    });
  }
});
el("user-115-server").onchange = renderUserAccounts;
el("user-115-filter").oninput = renderUserAccounts;
el("user-115-add").onclick = () => editUser(null);
el("user-115-cancel").onclick = closeUserEditor;
el("user-115-editor").onkeydown = (event) => { if (event.key === "Escape") closeUserEditor(); };
el("user-115-global").onclick = () => {
  const server = selectedUserServer();
  server.user_115 = null;
  server.user_115_by_name = null;
  renderUserAccounts();
};
el("user-115-list").onclick = async (event) => {
  const button = event.target.closest("button");
  if (!button) return;
  const server = selectedUserServer();
  const legacy = button.dataset.legacy === "true";
  if (button.dataset.userEdit !== undefined) {
    editUser(button.dataset.userEdit, legacy);
  } else if (button.dataset.userRemove !== undefined && await askConfirm("移除此用户的 115 绑定？")) {
    delete (legacy ? server.user_115 : server.user_115_by_name)[button.dataset.userRemove];
    renderUserAccounts();
  }
};
el("cache").addEventListener("click", async (event) => {
  const key = event.target.closest("button") && event.target.closest("button").dataset.cacheKey;
  if (!key) return;
  try {
    await api("/api/v1/reverse/cache/clear_url_cache", { method: "POST", body: JSON.stringify({ key }) });
    await loadCache();
    toast("已清除该条缓存", "ok");
  } catch (error) { toast(error.message, "bad"); }
});
el("add-server").onclick = () => {
  state.settings.emby_servers.push({ name: "emby", host: "http://127.0.0.1:8096", proxy_port: 8098, public_address: "", filepath_mapping: "", local_filepath: "", direct_path: "", library_roots: "", switch: true });
  openEditor(state.settings.emby_servers.length - 1);
};
el("editor-close").onclick = closeEditor;
el("editor-cancel").onclick = closeEditor;
el("editor-save").onclick = saveEditor;
el("save-top").onclick = saveSettings;
el("reload").onclick = () => {
  if (state.page === "activity") return loadActivity();
  if (state.page === "requests") return loadAdminRequests();
  if (state.page === "logs") return startLogs();
  return reloadAll();
};
el("cache-refresh").onclick = loadCache;
el("cache-filter").oninput = (event) => { state.filter = event.target.value; renderCache(); };
el("index-clear").onclick = async () => {
  if (!(await askConfirm("清空索引库？下次播放会重新列目录，慢一次。"))) return;
  try { await api("/api/v1/reverse/cache/clear_index", { method: "POST", body: "{}" }); toast("索引已清空", "ok"); }
  catch (error) { toast(error.message, "bad"); }
};
el("cache-clear").onclick = async () => {
  if (!(await askConfirm("清空所有直链缓存？"))) return;
  try { await api("/api/v1/reverse/cache/clear_all_url_cache", { method: "POST", body: "{}" }); await loadCache(); toast("缓存已清空", "ok"); }
  catch (error) { toast(error.message, "bad"); }
};
async function test115(account, cookieId, resultId, buttonId, fields = {}) {
  const result = el(resultId);
  const button = el(buttonId);
  result.textContent = "测试中 …";
  button.disabled = true;
  try {
    const cookie = el(cookieId).value.trim() || fields.cookie || "";
    const body = await api("/api/v1/p115/test", { method: "POST", body: JSON.stringify({ ...fields, account, cookie }) });
    const data = body.data;
    result.textContent = data.ok ? "已连通" + (data.roots.length ? " · 根目录 " + data.roots.join(" / ") : "") : data.error;
    toast(data.ok ? "115 连通" : "115 测试失败", data.ok ? "ok" : "bad");
  } catch (error) {
    result.textContent = error.message;
    toast(error.message, "bad");
  } finally { button.disabled = false; }
}
el("test115").onclick = () => test115("primary", "cookie", "test-result", "test115");
el("test-rapid115").onclick = () => test115("secondary", "rapid-cookie", "test-rapid-result", "test-rapid115");
el("user-115-test").onclick = () => {
  const server = selectedUserServer();
  const username = el("user-115-username").value.trim();
  const legacy = editingUser?.legacy ? editingUser.key : editingUser?.account?.from_legacy_user;
  return test115("user", "user-115-cookie", "user-115-test-result", "user-115-test", {
    ...(legacy ? { user_id: legacy } : { username }),
    host: server.host, proxy_port: server.proxy_port, cookie: editingUser?.account?.cookie,
  });
};
el("gate-go").onclick = () => unlock(el("gate-token").value.trim());
el("gate-token").addEventListener("keydown", (event) => { if (event.key === "Enter") el("gate-go").click(); });
el("theme").onclick = () => {
  const next = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
  document.documentElement.dataset.theme = next;
  localStorage.setItem("pley302_theme", next);
};

/* -- boot ------------------------------------------------------------- */
const mark = '<svg viewBox="0 0 24 24" fill="currentColor" width="18" height="18"><path d="M12 2l9 5v10l-9 5-9-5V7l9-5zm0 3.3L6 8.6v6.8l6 3.3 6-3.3V8.6l-6-3.3z"/></svg>';
el("mark").innerHTML = mark;
el("mark2").innerHTML = mark;
el("theme").innerHTML = ICON.theme;
el("gate-token").type = "pass" + "word";
const savedTheme = localStorage.getItem("pley302_theme");
document.documentElement.dataset.theme = savedTheme || (window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light");
el("gate-token").value = state.token;
if (state.token) {
  unlock(state.token).catch(() => lock());
  loadCache().catch(() => {});
}
setInterval(() => { if (!el("shell").hidden) loadCache().catch(() => {}); }, 15000);

function adminDuration(seconds) {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds % 3600 / 60);
  return hours ? hours + ' 小时 ' + minutes + ' 分' : minutes ? minutes + ' 分' : seconds + ' 秒';
}
async function loadActivity() {
  el('activity-recent').textContent = '正在读取观影记录…';
  try {
    const dashboard = await api('/api/v1/watch');
    el('activity-stats').innerHTML = [
      ['累计观看', adminDuration(dashboard.watched)], ['播放次数', dashboard.sessions], ['观影用户', dashboard.viewers],
    ].map(([label, value]) => `<div class="card stat"><div><div class="k">${esc(label)}</div><div class="v">${esc(value)}</div></div></div>`).join('');
    el('activity-recent').innerHTML = dashboard.recent.length
      ? `<table><thead><tr><th>用户</th><th>片名</th><th>播放时间</th><th>观看时长</th></tr></thead><tbody>${
        dashboard.recent.map((item) => `<tr><td>${esc(item.username || '未显示用户名')}</td>
          <td>${esc(item.title || '媒体 ' + item.item_id)}${item.series ? `<div class="soft">${esc(item.series)}</div>` : ''}</td>
          <td>${esc(new Date(item.started_at).toLocaleString())}</td><td class="tabular">${esc(adminDuration(item.watched))}</td></tr>`).join('')
      }</tbody></table>`
      : '<p class="empty">暂无观影记录。</p>';
  } catch (error) { el('activity-recent').textContent = error.message; }
}

const requestStatuses = { pending: '待处理', approved: '已通过', rejected: '未通过', fulfilled: '已完成' };
let adminRequestPage = 1;
let adminRequestVersion = 0;
async function loadAdminRequests() {
  const version = ++adminRequestVersion;
  el('request-table').textContent = '正在读取求片…';
  try {
    const params = new URLSearchParams({ status: el('request-status-filter').value, page: adminRequestPage });
    const data = await api('/api/v1/requests?' + params);
    if (version !== adminRequestVersion) return;
    const pages = Math.max(1, Math.ceil(data.total / 30));
    if (data.page > pages) {
      adminRequestPage = pages;
      return loadAdminRequests();
    }
    el('request-pages').hidden = pages <= 1;
    el('request-page').textContent = data.page + ' / ' + pages;
    el('request-prev').disabled = data.page <= 1;
    el('request-next').disabled = data.page >= pages;
    el('request-table').innerHTML = data.items.length
      ? `<table><thead><tr><th>条目</th><th>用户</th><th>提交时间</th><th>处理</th></tr></thead><tbody>${
        data.items.map((item) => `<tr>
          <td><strong>${esc(item.title)}</strong><div class="soft">${item.kind === 'tv' ? '电视剧' : '电影'}</div></td>
          <td>${esc(item.username)}</td><td>${esc(new Date(item.created_at).toLocaleString())}</td>
          <td><form class="request-controls" data-id="${item.id}" data-updated="${item.updated_at}">
            <select name="status" aria-label="处理状态">${Object.entries(requestStatuses).map(([status, label]) =>
              `<option value="${status}"${item.status === status ? ' selected' : ''}>${label}</option>`
            ).join('')}</select>
            <input name="note" aria-label="处理说明" placeholder="处理说明" value="${esc(item.note)}" maxlength="500">
            <button class="btn" type="submit">保存</button>
          </form></td></tr>`).join('')
      }</tbody></table>`
      : '<p class="empty">这个分类暂无求片。</p>';
  } catch (error) { if (version === adminRequestVersion) el('request-table').textContent = error.message; }
}
el('request-status-filter').onchange = () => { adminRequestPage = 1; loadAdminRequests(); };
el('request-prev').onclick = () => { adminRequestPage--; loadAdminRequests(); };
el('request-next').onclick = () => { adminRequestPage++; loadAdminRequests(); };
el('request-table').onsubmit = async (event) => {
  event.preventDefault();
  const form = event.target;
  const button = form.querySelector('button');
  button.disabled = true;
  const fields = new FormData(form);
  try {
    await api('/api/v1/requests/' + form.dataset.id, { method: 'PATCH', body: JSON.stringify({
      status: fields.get('status'), note: fields.get('note'), updated_at: Number(form.dataset.updated),
    }) });
    toast('已更新求片进度', 'ok');
    await loadAdminRequests();
  } catch (error) { toast(error.message, 'bad'); }
  finally { button.disabled = false; }
};

let logStream;
let logRetry;
let logPaused = false;
const logSeen = new Set();
function stopLogs() {
  clearTimeout(logRetry);
  logStream?.abort();
  logStream = undefined;
}
function addLog(entry) {
  const key = JSON.stringify(entry);
  if (logSeen.has(key)) return;
  logSeen.add(key);
  const list = el('log-body');
  const atEnd = list.scrollHeight - list.scrollTop - list.clientHeight < 45;
  const row = document.createElement('div');
  row.className = 'log-line';
  const time = document.createElement('time');
  time.className = 'log-time';
  time.textContent = new Date(entry.time).toLocaleTimeString();
  const level = document.createElement('span');
  level.className = 'log-level';
  level.dataset.level = entry.level;
  level.textContent = entry.level;
  const message = document.createElement('span');
  message.textContent = entry.message;
  message.title = entry.target;
  row.append(time, level, message);
  list.append(row);
  if (list.children.length > 300) {
    list.firstChild.remove();
    logSeen.delete(logSeen.values().next().value);
  }
  if (atEnd) list.scrollTop = list.scrollHeight;
}
async function startLogs() {
  stopLogs();
  if (logPaused) return;
  const controller = new AbortController();
  logStream = controller;
  el('log-status').textContent = '连接中';
  try {
    const response = await fetch('/api/v1/logs', {
      headers: { Authorization: 'Bearer ' + state.token }, signal: controller.signal, cache: 'no-store',
    });
    if (response.status === 401 || response.status === 403) {
      el('log-status').textContent = '需要管理令牌';
      return;
    }
    if (!response.ok || !response.body) throw new Error('连接中断');
    el('log-status').textContent = '实时更新';
    const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
    let pending = '';
    while (true) {
      const { done, value } = await reader.read();
      if (done || controller.signal.aborted) break;
      pending += value;
      const events = pending.split('\n\n');
      pending = events.pop();
      for (const event of events) {
        const data = event.split('\n').find((line) => line.startsWith('data:'));
        if (data) addLog(JSON.parse(data.slice(5)));
      }
    }
  } catch (error) {
    if (controller.signal.aborted) return;
    el('log-status').textContent = '连接中断';
  }
  if (!controller.signal.aborted && state.page === 'logs' && !logPaused) {
    el('log-status').textContent = '正在重连';
    logRetry = setTimeout(startLogs, 2500);
  }
}
el('log-toggle').onclick = () => {
  logPaused = !logPaused;
  el('log-toggle').textContent = logPaused ? '继续' : '暂停';
  if (logPaused) {
    stopLogs();
    el('log-status').textContent = '已暂停';
  } else startLogs();
};
