import { useEffect, useState } from 'react';
import {
  Activity, ArrowUpRight, Bell, ChartNoAxesColumn, Clock3, Cloud, Film, Gauge, LayoutGrid, Link2,
  ListVideo, RefreshCw, ScanSearch, Server, Settings2, Terminal, Users,
} from 'lucide-react';
import {
  Badge, Button, Empty, Feedback, Metric, PageHeading, Panel, ResourceState, Shell,
  duration, useResource, useTheme, useToast,
} from './shared.jsx';
import { Announcements, Cache, Logs, Requests, WatchStatistics, cacheEntries, redirectHost, shortPath } from './operations.jsx';
import { Configuration, savePayload } from './configuration.jsx';
import { adminApi, returnToPortal } from './admin-api.js';
import { MissingEpisodes } from './media-automation.jsx';
import { UserManagement } from './user-management.jsx';

const settingsPath = '/api/v1/settings';
const healthPath = '/api/v1/health';
const cachePath = '/api/v1/reverse/cache/url_cache';
const editable = new Set(['servers', 'p115', 'settings']);

const groups = [
  { label: '监控', items: [
    { id: 'overview', label: '概览', icon: LayoutGrid },
    { id: 'activity', label: '观影统计', icon: ChartNoAxesColumn },
    { id: 'requests', label: '求片管理', icon: ListVideo },
    { id: 'missing', label: '缺集工单', icon: ScanSearch, localOnly: true },
    { id: 'announcements', label: '全站公告', icon: Bell },
    { id: 'logs', label: '实时日志', icon: Terminal },
  ] },
  { label: '账号与网盘', items: [
    { id: 'users', label: '用户管理', icon: Users, localOnly: true },
    { id: 'p115', label: '115 网盘', icon: Cloud },
  ] },
  { label: '配置', items: [
    { id: 'servers', label: '服务器', icon: Server },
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
  const toast = useToast();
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
  return <Shell label="管理控制台" groups={visibleGroups} page={page} onNavigate={navigate}
    profile={user} theme={theme} link={user.media ? portalLink : undefined} onLogout={logout}>
    {!canEdit && notice}
    {page === 'overview' && <Overview health={health} cache={cache} config={config} onRefresh={refresh} onNavigate={navigate} />}
    {page === 'activity' && <WatchStatistics local={!user.media} theme={theme.theme} />}
    {page === 'requests' && <Requests />}
    {page === 'missing' && !user.media && <MissingEpisodes onSettings={() => navigate('settings')} onServers={() => navigate('servers')} />}
    {page === 'users' && !user.media && <UserManagement onServers={() => navigate('servers')} onSettings={() => navigate('settings')} />}
    {page === 'announcements' && <Announcements />}
    <Logs active={page === 'logs'} />
    {page === 'cache' && <Cache resource={cache} />}
    {canEdit && <Configuration page={page} settings={settings} resource={config} onEdit={edit}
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

function Overview({ health, cache, config, onRefresh, onNavigate }) {
  const servers = health.data?.servers ?? [];
  const entries = cacheEntries(cache.data);
  const cookieSet = config.data?.p115.cookie_set;
  const uptime = health.data?.uptime_seconds;
  const uptimeText = uptime == null ? '—'
    : uptime >= 86400 ? Math.floor(uptime / 86400) + ' 天 ' + duration(uptime % 86400) : duration(uptime);
  const portsText = servers.map((server) => server.proxy_port).join(' / ') || '—';
  const statusText = health.loading && !health.data ? '连接中' : health.error ? '连接异常' : '运行中';

  const quickItems = [
    { id: 'servers', label: '服务器管理', icon: Server, tone: 'sky' },
    { id: 'p115', label: '115 网盘', icon: Cloud, tone: 'violet' },
    { id: 'requests', label: '求片管理', icon: ListVideo, tone: 'amber' },
    { id: 'logs', label: '实时日志', icon: Terminal, tone: 'emerald' },
    { id: 'cache', label: '直链缓存', icon: Link2, tone: 'amber' },
    { id: 'settings', label: '系统设置', icon: Settings2, tone: 'sky' },
  ];

  return <>
    <PageHeading eyebrow="DASHBOARD" title="概览" description="监控反代服务、115 网盘与直链缓存的实时运行状态。"
      actions={<Button variant="primary" icon={RefreshCw} onClick={onRefresh} disabled={health.loading}>刷新状态</Button>} />
    <div className="metric-row metric-row--4">
      <Metric label="服务状态" value={statusText} icon={Activity} tone="emerald" />
      <Metric label="监听端口" value={portsText} icon={Server} tone="sky" />
      <Metric label="直链缓存" value={cache.data ? entries.length.toLocaleString() : '—'} icon={Link2} tone="amber" />
      <Metric label="115 主号" value={cookieSet == null ? '—' : cookieSet ? '已配置' : '未配置'} icon={Cloud} tone="violet" />
    </div>
    {config.error && <Feedback>{config.error}</Feedback>}
    <div className="bento-grid bento-grid--3">
      <Panel title="运行状态" tone="emerald" seamless>
        <div className="panel-body">
          <div className="pill-row">
            <Badge tone={health.error ? 'error' : 'success'}>{health.error ? '服务 异常' : '服务 正常'}</Badge>
            <Badge tone={cookieSet ? 'success' : 'warning'}>{cookieSet ? '115 已连接' : '115 未配置'}</Badge>
            {health.data && <Badge tone="info">v{health.data.version}</Badge>}
          </div>
          <div className="info-tiles">
            <div className="info-tile">
              <span className="info-tile-label"><Clock3 size={14} aria-hidden="true" />运行时长</span>
              <strong className="tabular">{uptimeText}</strong>
            </div>
            <div className="info-tile">
              <span className="info-tile-label"><Server size={14} aria-hidden="true" />启用服务器</span>
              <strong className="tabular">{health.data ? servers.length + ' 台' : '—'}</strong>
            </div>
            <div className="info-tile">
              <span className="info-tile-label"><Link2 size={14} aria-hidden="true" />活跃直链</span>
              <strong className="tabular">{cache.data ? entries.length.toLocaleString() + ' 条' : '—'}</strong>
            </div>
            <div className="info-tile">
              <span className="info-tile-label"><Activity size={14} aria-hidden="true" />运行状态</span>
              <strong>{health.error || (health.data ? '全部正常' : '读取中…')}</strong>
            </div>
          </div>
        </div>
      </Panel>
      <Panel title="服务事项" tone="amber" seamless>
        <div className="panel-body">
          <div className="matter-grid">
            <div className="matter-card">
              <p>启用服务器</p>
              <div className="matter-foot">
                <strong>{health.data ? servers.length : '—'}</strong>
                <Badge tone={servers.length ? 'success' : 'warning'}>{servers.length ? '运行中' : '未启用'}</Badge>
              </div>
            </div>
            <div className="matter-card">
              <p>活跃直链缓存</p>
              <div className="matter-foot">
                <strong>{cache.data ? entries.length : '—'}</strong>
                <Badge tone={entries.length ? 'info' : 'neutral'}>{entries.length ? '缓存中' : '已清空'}</Badge>
              </div>
            </div>
          </div>
        </div>
      </Panel>
      <Panel title="快捷动作" tone="amber" seamless>
        <div className="panel-body">
          <div className="quick-actions">
            {quickItems.map(({ id, label, icon: Icon, tone }) => (
              <button type="button" key={id} className={`quick-action quick-action--${tone}`} onClick={() => onNavigate(id)}>
                <span className="quick-action-icon" aria-hidden="true"><Icon size={16} /></span>
                <span>{label}</span>
              </button>
            ))}
          </div>
        </div>
      </Panel>
    </div>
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
