import { useEffect, useState } from 'react';
import {
  Activity, ArrowUpRight, ChartNoAxesColumn, Cloud, Film, Gauge, LayoutGrid, Link2,
  ListVideo, RefreshCw, Server, Settings2, Terminal,
} from 'lucide-react';
import {
  Badge, Button, Empty, Feedback, Metric, PageHeading, Panel, ResourceState, Shell,
  duration, useResource, useTheme,
} from './shared.jsx';
import { Cache, Logs, Requests, WatchStatistics, cacheEntries, redirectHost, shortPath } from './operations.jsx';
import { Configuration, savePayload } from './configuration.jsx';
import { adminApi, returnToPortal } from './admin-api.js';

const settingsPath = '/api/v1/settings';
const healthPath = '/api/v1/health';
const cachePath = '/api/v1/reverse/cache/url_cache';
const editable = new Set(['servers', 'p115', 'settings']);

const groups = [
  { label: '监控', items: [
    { id: 'overview', label: '概览', icon: LayoutGrid },
    { id: 'activity', label: '观影统计', icon: ChartNoAxesColumn },
    { id: 'requests', label: '求片管理', icon: ListVideo },
    { id: 'logs', label: '实时日志', icon: Terminal },
  ] },
  { label: '配置', items: [
    { id: 'servers', label: '服务器', icon: Server },
    { id: 'p115', label: '网盘', icon: Cloud },
    { id: 'cache', label: '直链缓存', icon: Link2 },
    { id: 'settings', label: '设置', icon: Settings2 },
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

function AdminWorkspace({ user, theme }) {
  const [page, setPage] = useState('overview');
  const [draft, setDraft] = useState(null);
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState(null);
  const health = useResource(readData, healthPath);
  const config = useResource(readData, settingsPath);
  const cache = useResource(readData, cachePath);
  const settings = draft ?? config.data;

  useEffect(() => {
    if (page !== 'overview' && page !== 'cache') return;
    const timer = setInterval(cache.refresh, 15000);
    return () => clearInterval(timer);
  }, [page, cache.refresh]);

  function inform(message, tone = 'success') {
    setFeedback({ message, tone });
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
      const { data } = await adminApi(settingsPath, { method: 'POST', body: savePayload(settings) });
      setDraft(null);
      config.refresh();
      health.refresh();
      inform('已保存并应用 · 监听端口 ' + (data.ports.join(' / ') || '—') + (data.admin_port_changed ? '（管理端口改动需重启）' : ''));
    } catch (error) {
      inform('保存失败：' + error.message, 'error');
    } finally {
      setSaving(false);
    }
  }

  async function logout() {
    try {
      await adminApi('/api/portal/logout', { method: 'POST' });
      location.replace('/');
    } catch (error) {
      inform(error.message, 'error');
    }
  }

  const canEdit = editable.has(page);
  const canSave = draft && !saving;
  const notice = feedback && <div className="workspace-feedback">
    <Feedback tone={feedback.tone}>{feedback.message}</Feedback>
    <Button variant="ghost" onClick={() => setFeedback(null)}>关闭提示</Button>
  </div>;
  return <Shell label="管理控制台" groups={groups} page={page} onNavigate={navigate}
    profile={user} theme={theme} link={user.media ? portalLink : undefined} onLogout={logout}>
    {!canEdit && notice}
    {page === 'overview' && <Overview health={health} cache={cache} config={config} onRefresh={refresh} onNavigate={navigate} />}
    {page === 'activity' && <WatchStatistics />}
    {page === 'requests' && <Requests />}
    <Logs active={page === 'logs'} />
    {page === 'cache' && <Cache resource={cache} />}
    {canEdit && <Configuration page={page} settings={settings} resource={config} onEdit={edit}
      saving={saving || (!draft && config.loading)}>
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

function Overview({ health, cache, config, onRefresh, onNavigate }) {
  const servers = health.data?.servers ?? [];
  const entries = cacheEntries(cache.data);
  const provider = config.data?.provider || '115';
  const driveReady = provider === 'guangya'
    ? config.data?.guangya?.token_set
    : config.data?.p115?.cookie_set;
  const uptime = health.data?.uptime_seconds;

  return <>
    <PageHeading title="概览" description="监控反代服务、网盘和直链缓存的运行状态。"
      actions={<Button icon={RefreshCw} onClick={onRefresh} disabled={health.loading}>刷新</Button>} />
    <div className="status-banner">
      <div className="status-copy">
        <span className="status-icon"><Activity size={25} aria-hidden="true" /></span>
        <div><p>服务状态</p><h2>{health.loading && !health.data ? '正在连接' : health.error ? '连接失败' : '服务运行中'}</h2>
          <span>{health.error || (health.data ? servers.length + ' 台已启用的媒体服务器' : '正在读取服务状态…')}</span></div>
      </div>
      {health.data && <div className="status-details">
        <span>已运行<strong>{uptime >= 86400 ? Math.floor(uptime / 86400) + ' 天 ' + duration(uptime % 86400) : duration(uptime)}</strong></span>
        <span>版本<strong>v{health.data.version}</strong></span>
      </div>}
    </div>
    <div className="metric-row">
      <Metric label="监听端口" value={servers.map((server) => server.proxy_port).join(' / ') || '—'} icon={Server} />
      <Metric label="直链缓存" value={cache.data ? entries.length.toLocaleString() : '—'} icon={Link2} />
      <Metric label={provider === 'guangya' ? '光鸭账号' : '115 主号'}
        value={driveReady == null ? '—' : driveReady ? '已配置' : '未配置'} icon={Cloud} />
    </div>
    {config.error && <Feedback>{config.error}</Feedback>}
    <div className="split-grid">
      <Panel title="媒体服务器" actions={<Button icon={ArrowUpRight} variant="ghost" onClick={() => onNavigate('servers')}>管理</Button>}>
        <ResourceState resource={health} loading="正在读取服务器…">{() => servers.length
          ? <ul className="summary-list">{servers.map((server) => <li key={server.proxy_port}>
            <span className="list-icon"><Server size={18} aria-hidden="true" /></span>
            <div><strong>{server.name}</strong><small>{server.host}</small></div>
            <div className="summary-meta"><Badge tone="success">已启用</Badge><small>{server.redirects} 条直链</small></div>
          </li>)}</ul> : <Empty icon={Server}>还没有启用中的服务器。</Empty>}</ResourceState>
      </Panel>
      <Panel title="最近的直链" actions={<Button icon={ArrowUpRight} variant="ghost" onClick={() => onNavigate('cache')}>查看</Button>}>
        <ResourceState resource={cache} loading="正在读取直链缓存…">{() => entries.length
          ? <ul className="summary-list">{entries.slice(0, 5).map(([key, entry]) => <li key={key}>
            <span className="list-icon"><Link2 size={18} aria-hidden="true" /></span>
            <div><strong>{shortPath(entry.original_url)}</strong><small>{entry.user_agent || '—'}{redirectHost(entry.redirect_url) && ' · ' + redirectHost(entry.redirect_url)}</small></div>
          </li>)}</ul> : <Empty icon={Gauge}>暂无缓存。</Empty>}</ResourceState>
      </Panel>
    </div>
  </>;
}
