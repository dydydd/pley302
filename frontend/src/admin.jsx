import { useEffect, useRef, useState } from 'react';
import {
  Activity, ArrowUpRight, Bell, ChartNoAxesColumn, Cloud, Film, Gauge, LayoutGrid, Link2,
  ListVideo, RefreshCw, Server, Settings2, Terminal, Users, Wifi,
} from 'lucide-react';
import {
  Badge, Button, Empty, Feedback, Metric, PageHeading, Panel, ResourceState, Shell,
  duration, useResource, useTheme, useToast,
} from './shared.jsx';
import { Announcements, Cache, Requests, WatchStatistics, cacheEntries, redirectHost, shortPath } from './operations.jsx';
import { Logs } from './logs.jsx';
import { Configuration, savePayload } from './configuration.jsx';
import { adminApi, returnToPortal } from './admin-api.js';
import { UserManagement } from './user-management.jsx';

const settingsPath = '/api/v1/settings';
const healthPath = '/api/v1/health';
const cachePath = '/api/v1/reverse/cache/url_cache';
const editable = new Set(['servers', 'playback-lines', 'p115', 'settings']);

const groups = [
  { label: '监控', items: [
    { id: 'overview', label: '概览', icon: LayoutGrid },
    { id: 'activity', label: '观影统计', icon: ChartNoAxesColumn },
    { id: 'requests', label: '求片管理', icon: ListVideo },
    { id: 'announcements', label: '全站公告', icon: Bell },
    { id: 'logs', label: '实时日志', icon: Terminal, localOnly: true },
  ] },
  { label: '账号与网盘', items: [
    { id: 'users', label: '用户管理', icon: Users, localOnly: true },
    { id: 'p115', label: '网盘', icon: Cloud, localOnly: true },
  ] },
  { label: '配置', items: [
    { id: 'servers', label: '服务器', icon: Server, localOnly: true },
    { id: 'playback-lines', label: '播放线路', icon: Link2, localOnly: true },
    { id: 'cache', label: '直链缓存', icon: Link2, localOnly: true },
    { id: 'settings', label: '设置', icon: Settings2, localOnly: true },
  ] },
];
const portalLink = { href: '/portal', label: '用户面板', icon: Film };

async function readData(path, options) {
  return (await adminApi(path, options)).data;
}

export function AdminApp() {
  const theme = useTheme();
  const profile = useResource(adminApi, '/api/portal/me');
  const user = profile.data?.role === 'admin' ? profile.data : null;
  useEffect(() => {
    if (profile.data && !user) returnToPortal(403);
  }, [profile.data, user]);

  if (!user) return <main className="boot">
    <ResourceState resource={profile} loading="正在检查管理权限…">{() => <p>正在返回用户面板…</p>}</ResourceState>
  </main>;
  return <AdminWorkspace user={user} theme={theme} />;
}

const probeClock = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false });
const defaultProbeTargets = [
  { id: 'tmdb', kind: 'tmdb', name: 'TMDB', status: 'idle', detail: '片库元数据与搜片服务' },
  { id: 'emby', kind: 'emby', name: 'Emby / Jellyfin', status: 'idle', detail: '已启用的媒体服务器' },
  { id: 'moviepilot', kind: 'moviepilot', name: 'MoviePilot', status: 'idle', detail: '求片与自动补集服务' },
];

function latencyClass(item) {
  if (item.status === 'unconfigured') return 'latency-pill--muted';
  if (item.status === 'error') return 'latency-pill--error';
  if (item.status !== 'ok' || item.latency_ms == null) return 'latency-pill--muted';
  if (item.latency_ms < 150) return 'latency-pill--fast';
  if (item.latency_ms < 450) return 'latency-pill--mid';
  return 'latency-pill--slow';
}

function latencyLabel(item) {
  if (item.status === 'unconfigured') return '未配置';
  if (item.status === 'error') return '异常';
  if (item.status === 'ok' && item.latency_ms != null) return item.latency_ms + ' ms';
  return '待检测';
}

function dotClass(status) {
  if (status === 'ok') return 'status-dot--ok';
  if (status === 'error') return 'status-dot--error';
  return 'status-dot--muted';
}

function NetworkProbe() {
  const [open, setOpen] = useState(false);
  const [items, setItems] = useState(null);
  const [checkedAt, setCheckedAt] = useState(null);
  const [busy, setBusy] = useState('');
  const [error, setError] = useState('');
  const root = useRef(null);

  useEffect(() => {
    if (!open) return;
    function onPointerDown(event) {
      if (!root.current?.contains(event.target)) setOpen(false);
    }
    function onKeyDown(event) {
      if (event.key === 'Escape') setOpen(false);
    }
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);

  async function run(target = 'all') {
    setBusy(target);
    setError('');
    try {
      const reply = await adminApi('/api/v1/network/probe', { method: 'POST', body: { target } });
      const next = reply.data?.items ?? [];
      setCheckedAt(reply.data?.checked_at ?? Date.now());
      setItems((prev) => {
        if (target === 'all' || !prev) return next;
        const replaced = prev.filter((item) => item.kind !== target);
        const order = { tmdb: 0, emby: 1, moviepilot: 2 };
        return [...replaced, ...next].sort((a, b) => (order[a.kind] ?? 9) - (order[b.kind] ?? 9));
      });
    } catch (err) {
      setError(err.message);
    } finally {
      setBusy('');
    }
  }

  const list = items ?? defaultProbeTargets;
  const tested = items?.filter((item) => item.status !== 'unconfigured') ?? [];
  const overallDot = !items ? 'status-dot--muted'
    : tested.some((item) => item.status === 'error') ? 'status-dot--error'
      : tested.some((item) => item.latency_ms != null && item.latency_ms >= 450) ? 'status-dot--warn'
        : tested.length ? 'status-dot--ok' : 'status-dot--muted';

  return <div className="popover-anchor" ref={root}>
    <button type="button" className="network-trigger" aria-haspopup="dialog" aria-expanded={open}
      title={checkedAt ? `上游网络诊断 · 上次 ${probeClock.format(checkedAt)}` : '上游网络诊断'}
      onClick={() => setOpen((v) => !v)}>
      <Wifi size={15} aria-hidden="true" />
      <span className="network-trigger-label">网络</span>
      <span className={`status-dot ${overallDot}`} aria-hidden="true" />
    </button>
    {open && <div className="topbar-popover network-popover" role="dialog" aria-label="上游网络诊断">
      <div className="network-popover-head">
        <div>
          <strong>上游网络诊断</strong>
          <small className="muted">TMDB · 媒体服务器 · MoviePilot</small>
        </div>
        <Button variant="primary" icon={RefreshCw} disabled={Boolean(busy)} onClick={() => run('all')}>
          {busy === 'all' ? '测速中…' : '全部测速'}
        </Button>
      </div>
      {error && <div className="network-popover-error"><Feedback>{error}</Feedback></div>}
      <ul className="network-list">
        {list.map((item) => {
          const loading = busy === 'all' || busy === item.kind;
          return <li key={item.id}>
            <span className={`status-dot ${loading ? 'status-dot--loading' : dotClass(item.status)}`} aria-hidden="true" />
            <div className="network-row-info">
              <strong>{item.name}</strong>
              <small className="muted" title={item.detail}>{loading ? '正在探测延迟…' : item.detail}</small>
            </div>
            <span className={`latency-pill tabular ${loading ? 'latency-pill--muted' : latencyClass(item)}`}>
              {loading ? '…' : latencyLabel(item)}
            </span>
            <button type="button" className="network-retest" aria-label={`单独测速 ${item.name}`} title="单独测速"
              disabled={Boolean(busy)} onClick={() => run(item.kind)}>
              <RefreshCw size={13} aria-hidden="true" />
            </button>
          </li>;
        })}
      </ul>
      <div className="network-popover-foot">
        <span className="muted tabular">
          {checkedAt ? `上次检测 ${probeClock.format(checkedAt)}` : '点击测速时由服务端实时探测'}
        </span>
      </div>
    </div>}
  </div>;
}

function AdminWorkspace({ user, theme }) {
  const toast = useToast();
  const [page, setPage] = useState('overview');
  const [draft, setDraft] = useState(null);
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState(null);
  const health = useResource(readData, healthPath);
  const config = useResource(readData, settingsPath);
  const cache = useResource(readData, user.media ? null : cachePath);
  const settings = draft ?? config.data;

  useEffect(() => {
    if (user.media || (page !== 'overview' && page !== 'cache')) return;
    const timer = setInterval(cache.refresh, 15000);
    return () => clearInterval(timer);
  }, [page, cache.refresh, user.media]);

  function inform(message, tone = 'success') {
    setFeedback({ message, tone });
    toast(message, tone);
  }

  function navigate(next) {
    setFeedback(null);
    if (next !== page && next === 'overview') {
      health.refresh();
      cache.refresh();
    }
    if (next !== page && next === 'cache') cache.refresh();
    setPage(next);
  }

  function edit(mutate) {
    setDraft((current) => {
      const next = structuredClone(current ?? config.data);
      mutate(next);
      return next;
    });
  }

  function refresh() {
    health.refresh();
    cache.refresh();
    config.refresh();
  }

  async function save() {
    setSaving(true);
    setFeedback(null);
    try {
      const { data } = await adminApi(settingsPath, { method: 'POST', body: savePayload(settings, !user.media) });
      setDraft(null);
      config.refresh();
      health.refresh();
      inform('已保存并应用 · 监听端口 ' + (data.ports.join(' / ') || '—') + (data.restart_required ? '（部分设置将在重启后生效）' : ''));
    } catch (error) {
      inform('保存失败：' + error.message, 'error');
    } finally {
      setSaving(false);
    }
  }

  async function logout() {
    try {
      await adminApi('/api/portal/logout', { method: 'POST' });
      location.replace(user.media ? '/' : '/admin/login');
    } catch (error) {
      inform(error.message, 'error');
    }
  }

  const visibleGroups = user.media ? groups.map((group) => ({ ...group, items: group.items.filter((item) => !item.localOnly) })) : groups;
  const canEdit = editable.has(page);
  const canSave = draft && !saving;
  const notice = feedback && <div className="workspace-feedback">
    <Feedback tone={feedback.tone}>{feedback.message}</Feedback>
    <Button variant="ghost" onClick={() => setFeedback(null)}>关闭提示</Button>
  </div>;
  const uptime = health.data?.uptime_seconds;
  const uptimeText = uptime == null ? ''
    : '已运行 ' + (uptime >= 86400 ? Math.floor(uptime / 86400) + ' 天 ' + duration(uptime % 86400) : duration(uptime));
  return <Shell label="管理控制台" groups={visibleGroups.filter((group) => group.items.length)} page={page} onNavigate={navigate}
    profile={user} theme={theme} tools={user.media ? undefined : <NetworkProbe />}
    version={health.data?.version} versionTitle={uptimeText} online={!health.error}
    link={user.media ? portalLink : undefined} onLogout={logout}>
    {!canEdit && notice}
    {page === 'overview' && <Overview health={health} cache={cache} config={config} onRefresh={refresh} onNavigate={navigate} local={!user.media} />}
    {page === 'activity' && <WatchStatistics local={!user.media} theme={theme.theme} />}
    {page === 'requests' && <Requests />}
    {page === 'users' && !user.media && <UserManagement onServers={() => navigate('servers')} onSettings={() => navigate('settings')} />}
    {page === 'announcements' && <Announcements />}
    {!user.media && <Logs active={page === 'logs'} />}
    {page === 'cache' && <Cache resource={cache} />}
    {canEdit && <Configuration page={page} settings={settings} resource={config} onEdit={edit} onNavigate={navigate}
      saving={saving || (!draft && config.loading)} canManageCredentials={!user.media}>
      {settings && <div className="configuration-actions">
        {notice}
        <div className="actions">
          {draft && <Badge tone="warning">有未保存的更改</Badge>}
          <Button variant="primary" onClick={save} disabled={!canSave}>{saving ? '正在应用…' : '保存并应用'}</Button>
        </div>
      </div>}
    </Configuration>}
  </Shell>;
}

function Overview({ health, cache, config, onRefresh, onNavigate, local }) {
  const servers = health.data?.servers ?? [];
  const entries = cacheEntries(cache.data);
  const provider = config.data?.provider || '115';
  const driveReady = provider === 'guangya'
    ? config.data?.guangya?.token_set
    : config.data?.p115?.cookie_set;
  const uptime = health.data?.uptime_seconds;
  const uptimeText = uptime == null ? '—'
    : uptime >= 86400 ? Math.floor(uptime / 86400) + ' 天 ' + duration(uptime % 86400) : duration(uptime);
  const portsText = servers.map((server) => server.proxy_port).join(' / ') || '—';
  const statusText = health.loading && !health.data ? '连接中' : health.error ? '连接异常' : '运行中';

  const quickItems = [
    { id: 'servers', label: '服务器管理', icon: Server, tone: 'sky' },
    { id: 'p115', label: '网盘', icon: Cloud, tone: 'violet' },
    { id: 'requests', label: '求片管理', icon: ListVideo, tone: 'amber' },
    { id: 'logs', label: '实时日志', icon: Terminal, tone: 'emerald' },
    { id: 'cache', label: '直链缓存', icon: Link2, tone: 'amber' },
    { id: 'settings', label: '系统设置', icon: Settings2, tone: 'sky' },
  ];

  return <>
    <PageHeading eyebrow="DASHBOARD" title="概览" description="监控反代服务、网盘与直链缓存的实时运行状态。"
      actions={<Button variant="primary" icon={RefreshCw} onClick={onRefresh} disabled={health.loading}>刷新状态</Button>} />
    <div className="metric-row metric-row--4">
      <Metric label="服务状态" value={statusText} sub={`运行 ${uptimeText}`} icon={Activity} tone={health.error ? 'amber' : 'emerald'} />
      <Metric label="启用服务器" value={health.data ? servers.length + ' 台' : '—'} sub={`端口 ${portsText}`} icon={Server} tone="sky" />
      <Metric label="活跃直链缓存" value={cache.data ? entries.length.toLocaleString() : health.data ? servers.reduce((sum, server) => sum + server.redirects, 0).toLocaleString() : '—'} sub="302 实时缓存条目" icon={Link2} tone="amber" />
      <Metric label={provider === 'guangya' ? '光鸭账号' : '115 主号'} value={driveReady == null ? '—' : driveReady ? '已连接' : '未配置'}
        sub={driveReady ? '当前网盘已就绪' : '当前网盘未配置'} icon={Cloud} tone="violet" />
    </div>
    {config.error && <Feedback>{config.error}</Feedback>}
    <nav className="quick-strip" aria-label="快捷入口">
      {quickItems.filter(({ id }) => local || id === 'requests').map(({ id, label, icon: Icon }) => (
        <button type="button" key={id} className="quick-pill" onClick={() => onNavigate(id)}>
          <Icon size={15} aria-hidden="true" /><span>{label}</span>
        </button>
      ))}
    </nav>
    <div className="split-grid">
      <Panel title="媒体服务器" actions={local && <Button icon={ArrowUpRight} variant="ghost" onClick={() => onNavigate('servers')}>管理</Button>}>
        <ResourceState resource={health} loading="正在读取服务器…">{() => servers.length
          ? <ul className="summary-list">{servers.map((server) => <li key={server.proxy_port}>
            <span className="status-dot status-dot--ok" aria-hidden="true" />
            <div><strong>{server.name}</strong><small>{server.host} · :{server.proxy_port}</small></div>
            <div className="summary-meta"><Badge tone={server.listening === false ? 'warning' : 'success'}>{server.listening === false ? '未监听' : '运行中'}</Badge><small className="tabular">{server.redirects} 条直链</small></div>
          </li>)}</ul> : <Empty icon={Server}>还没有启用中的服务器。</Empty>}</ResourceState>
      </Panel>
      {local && <Panel title="最近的直链" actions={<Button icon={ArrowUpRight} variant="ghost" onClick={() => onNavigate('cache')}>查看</Button>}>
        <ResourceState resource={cache} loading="正在读取直链缓存…">{() => entries.length
          ? <ul className="summary-list summary-list--plain">{entries.slice(0, 6).map(([key, entry]) => <li key={key}>
            <div><strong>{shortPath(entry.original_url)}</strong><small>{entry.user_agent || '—'}{redirectHost(entry.redirect_url) && ' · ' + redirectHost(entry.redirect_url)}</small></div>
          </li>)}</ul> : <Empty icon={Gauge}>暂无缓存。</Empty>}</ResourceState>
      </Panel>}
    </div>
  </>;
}
