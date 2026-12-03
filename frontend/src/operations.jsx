import { SelectMenu } from './select-menu.jsx';
import { useEffect, useState } from 'react';
import {
  Bell, CalendarDays, Clock3, Link2, ListVideo, Play, RefreshCw, Search, Users, X,
} from 'lucide-react';
import { adminApi } from './admin-api.js';
import {
  Badge, Button, Confirm, DashedEmpty, Feedback, Field, Metric, Modal, PageHeading, Pagination, Panel,
  REQUEST_STATES, RequestBadge, ResourceState, Table, duration, useResource, useToast,
} from './shared.jsx';
import { AutomationStatus } from './media-automation.jsx';
import { Poster } from './portal-features.jsx';
import { WatchCharts, WatchGeography, WatchPeriod, summarizeWatchDays } from './watch-charts.jsx';
import { WatchTable } from './portal.jsx';

export function WatchStatistics({ local, theme }) {
  const [days, setDays] = useState('30');
  const [viewer, setViewer] = useState('');
  const [view, setView] = useState('all');
  const [recentQuery, setRecentQuery] = useState('');
  const [recentKind, setRecentKind] = useState('all');
  const resource = useResource(adminApi, '/api/v1/watch');
  const viewers = useResource(adminApi, '/api/v1/watch/viewers');
  const params = new URLSearchParams({ days });
  const owner = viewers.data?.find((item) => JSON.stringify([item.server, item.user_id]) === viewer);
  if (owner) {
    params.set('server', owner.server);
    params.set('user_id', owner.user_id);
  }
  const analytics = useResource(adminApi, '/api/v1/watch/analytics?' + params);
  const geography = useResource(adminApi, local ? '/api/v1/watch/geography?days=' + days : null);

  function refresh() {
    resource.refresh();
    viewers.refresh();
    analytics.refresh();
    geography.refresh();
  }

  const periodStats = analytics.data?.days ? summarizeWatchDays(analytics.data.days) : null;
  const totalData = resource.data;
  const recent = totalData?.recent ?? [];
  const term = recentQuery.trim().toLowerCase();
  const filteredRecent = recent.filter((item) => {
    if (recentKind === 'movie' && item.series) return false;
    if (recentKind === 'tv' && !item.series) return false;
    if (!term) return true;
    return [item.username, item.title, item.series].some((v) => String(v ?? '').toLowerCase().includes(term));
  });

  const viewTabs = [
    ['all', '全部视图'],
    ['trends', '趋势分析'],
    ...(local ? [['geo', '地区分布']] : []),
    ['recent', '最近播放'],
  ];

  return <>
    <PageHeading eyebrow="ANALYTICS" title="观影统计"
      description={`按北京时间的开播日统计${owner ? ' · 当前筛选：' + (owner.username || owner.user_id) : ' · 全站汇总'}`}
      actions={<>
        <WatchPeriod value={days} onChange={setDays} />
        <div className="watch-viewer-filter">
          <SelectMenu aria-label="筛选观影用户" value={viewer} onChange={setViewer}
            options={[[ '', '全站用户' ], ...(viewers.data ?? []).map((item) => [
              JSON.stringify([item.server, item.user_id]),
              [item.username || item.user_id, item.server_name].filter(Boolean).join(' · '),
            ])]} />
          {viewer && <Button variant="ghost" icon={X} className="icon-button" aria-label="清除用户筛选" onClick={() => setViewer('')} />}
        </div>
        <Button variant="primary" icon={RefreshCw} onClick={refresh} disabled={resource.loading || analytics.loading}>刷新</Button>
      </>} />

    <Feedback>{viewers.error}</Feedback>

    <ResourceState resource={resource} loading="正在读取观影记录…">{(data) => <div className="metric-row metric-row--4">
      <Metric label={`近 ${days} 天观看时长`}
        value={periodStats ? duration(periodStats.totalSeconds) : '—'}
        sub={`全站累计 ${duration(data.watched)}`} icon={Clock3} tone="sky" />
      <Metric label={`近 ${days} 天播放次数`}
        value={periodStats ? periodStats.totalSessions.toLocaleString('zh-CN') + ' 次' : '—'}
        sub={`全站累计 ${data.sessions.toLocaleString('zh-CN')} 次`} icon={Play} tone="emerald" />
      <Metric label="活跃天数"
        value={periodStats ? `${periodStats.activeDays} / ${periodStats.dayCount} 天` : '—'}
        sub={periodStats?.peakSeconds ? `单日峰值 ${duration(periodStats.peakSeconds)}` : '暂无峰值记录'} icon={CalendarDays} tone="amber" />
      <Metric label="累计观影用户"
        value={data.viewers.toLocaleString('zh-CN') + ' 人'}
        sub={periodStats?.totalSessions ? `单次均长 ${duration(periodStats.avgSessionSeconds)}` : '全站去重用户'} icon={Users} tone="violet" />
    </div>}</ResourceState>

    <div className="tab-strip">
      <nav className="tab-strip-nav" aria-label="统计视图切换">
        {viewTabs.map(([key, label]) => (
          <button type="button" key={key} aria-pressed={view === key} onClick={() => setView(key)}>{label}</button>
        ))}
      </nav>
      {owner && <Badge tone="info">用户视图：{owner.username || owner.user_id}{owner.server_name ? ' · ' + owner.server_name : ''}</Badge>}
    </div>

    <div className="watch-page-sections">
      {(view === 'all' || view === 'trends') && <WatchCharts resource={analytics} />}
      {local && (view === 'all' || view === 'geo') && <WatchGeography resource={geography} theme={theme} />}
      {totalData && (view === 'all' || view === 'recent') && <Panel title="全站最近播放" actions={<div className="actions">
        <label className="search-field watch-recent-search"><Search size={15} aria-hidden="true" />
          <input type="search" value={recentQuery} onChange={(event) => setRecentQuery(event.target.value)}
            aria-label="搜索用户或片名" placeholder="搜索用户或片名…" />
        </label>
        <div className="segments" role="group" aria-label="筛选媒体类型">
          {[['all', '全部'], ['movie', '电影'], ['tv', '剧集']].map(([value, label]) => (
            <button type="button" key={value} aria-pressed={recentKind === value} onClick={() => setRecentKind(value)}>{label}</button>
          ))}
        </div>
      </div>}>
        <WatchTable recent={filteredRecent} admin />
      </Panel>}
    </div>
  </>;
}

export function Requests() {
  const [status, setStatus] = useState('');
  const [sort, setSort] = useState('recent');
  const [page, setPage] = useState(1);
  const [editing, setEditing] = useState(null);
  const [message, setMessage] = useState('');
  const resource = useResource(adminApi, '/api/v1/requests?' + new URLSearchParams({ status, page, sort }));
  const data = resource.data;
  const pages = Math.max(1, Math.ceil((data?.total ?? 0) / 30));

  useEffect(() => {
    if (data && data.page > pages) setPage(pages);
  }, [data, pages]);

  useEffect(() => {
    if (!data?.items.some((item) => item.automation_status && item.status === 'approved')) return;
    const timer = setInterval(() => {
      if (document.visibilityState === 'visible') resource.refresh();
    }, 15000);
    return () => clearInterval(timer);
  }, [data, resource.refresh]);

  return <>
    <PageHeading eyebrow="REQUESTS" title="求片管理" description="审核用户提交的电影和剧集求片，更新状态与处理说明。"
      actions={<Button variant="primary" icon={RefreshCw} onClick={resource.refresh} disabled={resource.loading}>刷新</Button>} />
    <Feedback tone="success">{message}</Feedback>
    <div className="filter-bar">
      <div className="segments" role="group" aria-label="筛选求片状态">
        {[['', '全部'], ...Object.entries(REQUEST_STATES)].map(([value, label]) => (
          <button type="button" key={value || 'all'} aria-pressed={status === value}
            onClick={() => { setStatus(value); setPage(1); }}>{label}</button>
        ))}
      </div>
      <div className="segments" role="group" aria-label="求片排序">
        {[['recent', '最新提交'], ['support', '支持最多']].map(([value, label]) => (
          <button type="button" key={value} aria-pressed={sort === value}
            onClick={() => { setSort(value); setPage(1); }}>{label}</button>
        ))}
      </div>
    </div>
    <Panel title="求片列表" actions={data && <span className="muted tabular">共 {data.total} 条</span>}>
      <ResourceState resource={resource} loading="正在读取求片…">{({ items }) => items.length
        ? <ul className="admin-request-list">{items.map((item) => <li key={item.id}>
          <span className="request-poster"><Poster src={item.poster} /></span>
          <div className="request-title"><strong>{item.title}</strong><small>{item.kind === 'tv' ? '电视剧' : '电影'} · {item.username} · {item.support_count ?? 0} 人支持</small>
            {item.note && <p>{item.note}</p>}<AutomationStatus item={item} /></div>
          <time className="muted">{new Date(item.created_at).toLocaleString()}</time>
          <RequestBadge status={item.status} />
          <Button onClick={() => { setMessage(''); setEditing(item); }} aria-label={'处理 ' + item.title}>处理</Button>
        </li>)}</ul> : <div className="panel-body"><DashedEmpty icon={ListVideo} title="这个分类暂无求片" description="切换上方状态筛选或等待用户提交新的求片。" /></div>}</ResourceState>
    </Panel>
    {data && <Pagination page={data.page} pages={pages} onChange={setPage} disabled={resource.loading} />}
    {editing && <RequestEditor item={editing} onClose={() => setEditing(null)} onSaved={() => {
      setEditing(null);
      setMessage('已更新求片进度。');
      resource.refresh();
    }} />}
  </>;
}

export function Announcements() {
  const toast = useToast();
  const resource = useResource(adminApi, '/api/v1/announcements');
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState(null);

  async function publish(event) {
    event.preventDefault();
    const form = event.currentTarget;
    const fields = new FormData(form);
    const title = String(fields.get('title') ?? '').trim();
    const body = String(fields.get('body') ?? '').trim();
    if (!title || !body) {
      setFeedback({ tone: 'error', message: '请填写完整的公告标题和正文。' });
      return;
    }
    setBusy(true);
    setFeedback(null);
    try {
      await adminApi('/api/v1/announcements', { method: 'POST', body: { title, body } });
      form.reset();
      toast('公告已发布到全站消息中心', 'success');
      resource.refresh();
    } catch (error) {
      setFeedback({ tone: 'error', message: error.message });
    } finally {
      setBusy(false);
    }
  }

  return <>
    <PageHeading eyebrow="ANNOUNCEMENTS" title="全站公告" description="向所有用户的消息中心广播通知或维护公告。" />
    <div className="announce-layout">
      <Panel title="发布新公告" className="announce-compose">
        <form className="panel-body form-stack" noValidate onSubmit={publish}>
          <Field label="公告标题"><input name="title" maxLength={100} required disabled={busy} placeholder="简明扼要的通知标题" /></Field>
          <Field label="公告正文"><textarea name="body" maxLength={3000} rows={6} required disabled={busy} placeholder="输入详细内容…" /></Field>
          <Feedback tone={feedback?.tone}>{feedback?.message}</Feedback>
          <div className="actions"><Button type="submit" variant="primary" icon={Bell} disabled={busy}>
            {busy ? '发布中…' : '发布全站公告'}
          </Button></div>
        </form>
      </Panel>
      <Panel title="已发布公告">
        <div className="panel-body">
          <ResourceState resource={resource} loading="正在读取公告…">{({ items }) => items.length
            ? <ul className="notice-list">{items.map((item) => <li key={item.id}>
              <div className="notice-heading"><strong>{item.title}</strong><time className="muted">{new Date(item.created_at).toLocaleString()}</time></div>
              <p>{item.body}</p>
            </li>)}</ul> : <DashedEmpty icon={Bell} title="暂无公告" description="在左侧撰写并发布你的第一条全站公告。" />}</ResourceState>
        </div>
      </Panel>
    </div>
  </>;
}

function RequestEditor({ item, onClose, onSaved }) {
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');

  async function submit(event) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    setSaving(true);
    setError('');
    try {
      await adminApi('/api/v1/requests/' + item.id, { method: 'PATCH', body: {
        status: form.get('status'), note: form.get('note'), updated_at: item.updated_at,
      } });
      onSaved();
    } catch (error) {
      setError(error.message);
    } finally {
      setSaving(false);
    }
  }

  return <Modal title="处理求片" onClose={onClose} busy={saving} compact>
    <form onSubmit={submit}>
      <div className="modal-body form-stack">
        <div><strong>{item.title}</strong><p className="muted">{item.username} · {new Date(item.created_at).toLocaleString()}</p></div>
        <Field label="处理状态"><SelectMenu name="status" data-initial-focus defaultValue={item.status}
          disabled={saving} options={Object.entries(REQUEST_STATES)} /></Field>
        {item.status === 'pending' && <p className="muted">审批通过后将进入自动处理，Emby 核实入库后会自动完成。</p>}
        <Field label="处理说明" hint="说明会显示在用户的求片进度中。">
          <textarea name="note" defaultValue={item.note} maxLength={500} rows={4} disabled={saving} />
        </Field>
        <Feedback>{error}</Feedback>
      </div>
      <footer><Button onClick={onClose} disabled={saving}>取消</Button>
        <Button type="submit" variant="primary" disabled={saving}>{saving ? '正在保存…' : '保存'}</Button></footer>
    </form>
  </Modal>;
}

export function cacheEntries(data) {
  return Object.entries(data?.cache ?? {});
}

export function redirectHost(url) {
  return (url ?? '').split('/')[2] ?? '';
}

export function shortPath(url) {
  const path = String(url ?? '').split(/[?#]/)[0];
  const parts = path.split('/').filter(Boolean);
  const prefix = parts[0]?.toLowerCase();
  const media = parts.length >= 2 && ['videos', 'audio', 'items'].includes(prefix);
  const value = media ? parts[1] : parts.length <= 2 ? path : '…/' + parts.slice(-2).join('/');
  let text = value;
  try { text = decodeURIComponent(value); } catch { /* Preserve malformed path escapes. */ }
  return media ? prefix + ' · ' + text : text;
}

const cacheActions = {
  clear_index: ['重建索引', '清空目录与文件索引？下次播放时会重新读取目录。', '索引已清空。'],
  clear_all_url_cache: ['清空直链', '清空所有直链缓存？', '直链缓存已清空。'],
  clear_url_cache: ['清除直链', '清除这条直链缓存？', '已清除该条缓存。'],
};

export function Cache({ resource }) {
  const [filter, setFilter] = useState('');
  const [action, setAction] = useState(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState('');
  const [error, setError] = useState('');
  const term = filter.trim().toLowerCase();
  const entries = cacheEntries(resource.data).filter(([, entry]) =>
    !term || (entry.original_url ?? '').toLowerCase().includes(term) || (entry.user_agent ?? '').toLowerCase().includes(term));

  function choose(type, key) {
    setAction({ type, key });
    setError('');
    setMessage('');
  }

  async function clearCache() {
    setBusy(true);
    setError('');
    try {
      await adminApi('/api/v1/reverse/cache/' + action.type, { method: 'POST', body: action.key ? { key: action.key } : {} });
      setMessage(cacheActions[action.type][2]);
      setAction(null);
      resource.refresh();
    } catch (error) {
      setError(error.message);
    } finally {
      setBusy(false);
    }
  }

  const totalEntries = cacheEntries(resource.data).length;
  return <>
    <PageHeading eyebrow="CACHE" title="直链缓存" description="查看播放器使用的暂存直链、剩余有效期和索引操作。"
      actions={<><Button icon={RefreshCw} onClick={resource.refresh} disabled={resource.loading}>刷新</Button>
        <Button onClick={() => choose('clear_index')}>重建索引</Button>
        <Button variant="danger" onClick={() => choose('clear_all_url_cache')}>清空直链</Button></>} />
    <Feedback tone="success">{message}</Feedback>
    <div className="filter-bar">
      <label className="search-field"><Search size={17} aria-hidden="true" />
        <input type="search" aria-label="按文件或播放器过滤" placeholder="按文件路径或播放器 User-Agent 过滤…" value={filter}
          onChange={(event) => setFilter(event.target.value)} />
      </label>
      {resource.data && <div className="stat-strip tabular">
        <span>活跃 <b>{totalEntries}</b></span>
        {term && <span>匹配 <b>{entries.length}</b></span>}
        <span>有效期 <b>{duration(resource.data.cache_expire ?? 900)}</b></span>
      </div>}
    </div>
    <Panel title="缓存列表">
      <ResourceState resource={resource} loading="正在读取直链缓存…">{(data) => entries.length ? <Table
        columns={['文件', '播放器', '目标节点', '剩余', '操作']} label="直链缓存列表">
        {entries.map(([key, entry]) => <tr key={key}>
          <td><strong>{shortPath(entry.original_url)}</strong><small className="cache-url">{entry.original_url}</small></td>
          <td>{entry.user_agent || '—'}{entry.device_id && <small>{entry.device_id.slice(0, 8)}</small>}</td>
          <td><code>{redirectHost(entry.redirect_url) || '—'}</code></td>
          <td className="tabular"><Badge>{duration(Math.max(0, Math.ceil((data.cache_expire ?? 900) - (Date.now() / 1000 - entry.timestamp))))}</Badge></td>
          <td><Button variant="ghost" onClick={() => choose('clear_url_cache', key)}>清除</Button></td>
        </tr>)}
      </Table> : <div className="panel-body"><DashedEmpty icon={Link2} title={term ? '没有匹配的缓存条目' : '当前暂无直链缓存'} description="当播放器请求 302 直链后，活跃缓存会实时显示在这里。" /></div>}</ResourceState>
    </Panel>
    {action && <Confirm title={cacheActions[action.type][0]} action={cacheActions[action.type][0]} busy={busy}
      onClose={() => setAction(null)} onConfirm={clearCache}
      message={<><p>{cacheActions[action.type][1]}</p><Feedback>{error}</Feedback></>} />}
  </>;
}
