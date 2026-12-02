import { SelectMenu } from './select-menu.jsx';
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import {
  Bell, Clock3, Film, Link2, ListVideo, Pause, Play, RefreshCw, Search, Terminal, Users,
} from 'lucide-react';
import { adminApi, returnToPortal } from './admin-api.js';
import {
  Badge, Button, Confirm, DashedEmpty, Empty, Feedback, Field, Metric, Modal, PageHeading, Pagination, Panel,
  REQUEST_STATES, RequestBadge, ResourceState, Table, duration, useResource, useToast,
} from './shared.jsx';
import { AutomationStatus } from './media-automation.jsx';
import { WatchCharts, WatchGeography, WatchPeriod } from './watch-charts.jsx';
import { WatchTable } from './portal.jsx';

export function WatchStatistics({ local, theme }) {
  const [days, setDays] = useState('30');
  const [viewer, setViewer] = useState('');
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

  return <>
    <PageHeading eyebrow="ANALYTICS" title="观影统计"
      actions={<Button variant="primary" icon={RefreshCw} onClick={refresh} disabled={resource.loading}>刷新</Button>} />
    <ResourceState resource={resource} loading="正在读取观影记录…">{(data) => <div className="metric-row">
      <Metric label="累计观看" value={duration(data.watched)} icon={Clock3} tone="sky" />
      <Metric label="累计播放" value={data.sessions} icon={Play} tone="emerald" />
      <Metric label="累计观影用户" value={data.viewers} icon={Users} tone="violet" />
    </div>}</ResourceState>
    <div className="toolbar-card account-admin-toolbar">
      <div className="actions">
        <WatchPeriod value={days} onChange={setDays} />
        <SelectMenu aria-label="观影用户" value={viewer} onChange={setViewer}
          options={[[ '', '全站用户' ], ...(viewers.data ?? []).map((item) => [
            JSON.stringify([item.server, item.user_id]),
            [item.username || item.user_id, item.server_name].filter(Boolean).join(' · '),
          ])]} />
      </div>
      <small className="muted">按北京时间的开播日统计</small>
    </div>
    <Feedback>{viewers.error}</Feedback>
    <WatchCharts resource={analytics} />
    {local && <WatchGeography resource={geography} theme={theme} />}
    {resource.data && <Panel title="全站最近播放"><WatchTable recent={resource.data.recent} admin /></Panel>}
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
    <div className="toolbar-card">
      <SelectMenu aria-label="筛选求片状态" value={status}
        onChange={(value) => { setStatus(value); setPage(1); }} options={[['', '全部状态'], ...Object.entries(REQUEST_STATES)]} />
      <SelectMenu aria-label="求片排序" value={sort} onChange={(value) => { setSort(value); setPage(1); }}
        options={[['recent', '最新提交'], ['support', '支持人数最多']]} />
    </div>
    <Panel title="求片列表">
      <ResourceState resource={resource} loading="正在读取求片…">{({ items }) => items.length
        ? <ul className="admin-request-list">{items.map((item) => <li key={item.id}>
          <span className="list-icon"><Film size={18} aria-hidden="true" /></span>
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
    <PageHeading eyebrow="ANNOUNCEMENTS" title="全站公告" />
    <div className="settings-stack">
      <Panel title="发布公告" tone="sky">
        <form className="panel-body form-stack" noValidate onSubmit={publish}>
          <Field label="公告标题"><input name="title" maxLength={100} required disabled={busy} /></Field>
          <Field label="公告正文"><textarea name="body" maxLength={3000} rows={5} required disabled={busy} /></Field>
          <Feedback tone={feedback?.tone}>{feedback?.message}</Feedback>
          <div className="actions"><Button type="submit" variant="primary" icon={Bell} disabled={busy}>
            {busy ? '发布中…' : '发布全站公告'}
          </Button></div>
        </form>
      </Panel>
      <Panel title="最近发布">
        <div className="panel-body">
          <ResourceState resource={resource} loading="正在读取公告…">{({ items }) => items.length
            ? <ul className="notice-list">{items.map((item) => <li key={item.id}>
              <strong>{item.title}</strong><time className="muted">{new Date(item.created_at).toLocaleString()}</time>
              <p>{item.body}</p>
            </li>)}</ul> : <DashedEmpty icon={Bell} title="暂无公告" />}</ResourceState>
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

  return <>
    <PageHeading eyebrow="CACHE" title="直链缓存" description="查看播放器使用的暂存直链、剩余有效期和索引操作。"
      actions={<><Button icon={RefreshCw} onClick={resource.refresh} disabled={resource.loading}>刷新</Button>
        <Button onClick={() => choose('clear_index')}>重建索引</Button>
        <Button variant="danger" onClick={() => choose('clear_all_url_cache')}>清空直链</Button></>} />
    <Feedback tone="success">{message}</Feedback>
    <div className="toolbar-card">
      <label className="search-field"><Search size={17} aria-hidden="true" />
        <input type="search" aria-label="按文件或播放器过滤" placeholder="按文件路径或播放器 User-Agent 过滤…" value={filter}
          onChange={(event) => setFilter(event.target.value)} />
      </label>
    </div>
    <Panel title="缓存列表">
      <ResourceState resource={resource} loading="正在读取直链缓存…">{(data) => entries.length ? <Table
        columns={['文件', '播放器', '目标', '剩余', '操作']} label="直链缓存列表">
        {entries.map(([key, entry]) => <tr key={key}>
          <td><code>{entry.original_url}</code></td>
          <td>{entry.user_agent || '—'}<small>{entry.device_id?.slice(0, 8)}</small></td>
          <td><code>{redirectHost(entry.redirect_url) || '—'}</code></td>
          <td className="tabular">{duration(Math.max(0, Math.ceil((data.cache_expire ?? 900) - (Date.now() / 1000 - entry.timestamp))))}</td>
          <td><Button variant="ghost" onClick={() => choose('clear_url_cache', key)}>清除</Button></td>
        </tr>)}
      </Table> : <div className="panel-body"><DashedEmpty icon={Link2} title={term ? '没有匹配的缓存条目' : '当前暂无直链缓存'} description="当播放器请求 302 直链后，活跃缓存会实时显示在这里。" /></div>}</ResourceState>
    </Panel>
    {action && <Confirm title={cacheActions[action.type][0]} action={cacheActions[action.type][0]} busy={busy}
      onClose={() => setAction(null)} onConfirm={clearCache}
      message={<><p>{cacheActions[action.type][1]}</p><Feedback>{error}</Feedback></>} />}
  </>;
}

export function Logs({ active }) {
  const [paused, setPaused] = useState(false);
  const [state, setState] = useState('连接中');
  const [entries, setEntries] = useState([]);
  const list = useRef(null);
  const follow = useRef(true);

  useLayoutEffect(() => {
    if (follow.current && list.current) list.current.scrollTop = list.current.scrollHeight;
  }, [active, entries]);

  useEffect(() => {
    if (!active || paused) return;
    const controller = new AbortController();
    let timer;
    async function connect() {
      setState('连接中');
      try {
        const response = await fetch('/api/v1/logs', { signal: controller.signal, cache: 'no-store' });
        if (controller.signal.aborted) return;
        if ([401, 403].includes(response.status)) return returnToPortal(response.status);
        if (!response.ok || !response.body) throw new Error('连接中断');
        setState('实时更新');
        const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
        let pending = '';
        while (!controller.signal.aborted) {
          const { value, done } = await reader.read();
          if (done || controller.signal.aborted) break;
          pending += value;
          const events = pending.split(/\r?\n\r?\n/);
          pending = events.pop();
          const added = events.flatMap((event) => {
            const line = event.split(/\r?\n/).find((value) => value.startsWith('data:'));
            if (!line) return [];
            try {
              const entry = JSON.parse(line.slice(5));
              return [[JSON.stringify(entry), entry]];
            } catch {
              return [];
            }
          });
          if (added.length) setEntries((previous) => [...new Map([...previous, ...added])].slice(-300));
        }
      } catch {
        if (controller.signal.aborted) return;
      }
      if (!controller.signal.aborted) {
        setState('正在重连');
        timer = setTimeout(connect, 2500);
      }
    }
    connect();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [active, paused]);

  if (!active) return null;
  return <>
    <PageHeading eyebrow="LIVE LOGS" title="实时日志" description="查看服务输出，可暂停更新以检查当前日志。"
      actions={<Button variant="primary" icon={paused ? Play : Pause} onClick={() => setPaused(!paused)}>{paused ? '继续' : '暂停'}</Button>} />
    <Panel title="服务日志" actions={<span role="status"><Badge tone={state === '实时更新' && !paused ? 'success' : 'neutral'}>
      {paused ? '已暂停' : state}</Badge></span>}>
      <div className="log-body" ref={list} role="region" aria-label="服务日志" tabIndex={0} onScroll={(event) => {
        const node = event.currentTarget;
        follow.current = node.scrollHeight - node.scrollTop - node.clientHeight < 45;
      }}>
        {entries.length ? entries.map(([key, entry]) => <div className="log-line" key={key}>
          <time>{new Date(entry.time).toLocaleTimeString()}</time>
          <span className="log-level" data-level={entry.level}>{entry.level}</span>
          <span title={entry.target}>{entry.message}</span>
        </div>) : <Empty icon={Terminal}>等待日志事件…</Empty>}
      </div>
    </Panel>
  </>;
}
