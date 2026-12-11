import { useCallback, useEffect, useState } from 'react';
import {
  Activity, ArrowRight, Clock3, Cloud, Film, ListVideo, Play, Plus, RefreshCw, Search, Settings2,
} from 'lucide-react';
import {
  Brand, Button, Empty, Feedback, Field, Metric, PageHeading, Pagination, Panel, RequestBadge,
  ResourceState, Shell, Table, ThemeButton, duration, portalApi, useResource, useTheme,
} from './shared.jsx';
import { Account } from './account.jsx';

const navigation = [{ items: [
  { id: 'watch', label: '观影记录', icon: Activity },
  { id: 'catalog', label: '求片', icon: Film },
  { id: 'requests', label: '我的求片', icon: ListVideo },
  { id: 'account', label: '115 账号', icon: Cloud },
] }];

const adminLink = { href: '/admin', label: '管理控制台', icon: Settings2 };
const requestKey = (kind, id) => kind + ':' + id;
const requestPages = (total) => Math.max(1, Math.ceil(total / 30));

function Login({ onLogin, theme }) {
  const sources = useResource(portalApi, '/servers');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const servers = sources.data?.servers ?? [];
  const local = sources.data?.local_login;
  const available = local || servers.length > 0;

  async function submit(event) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    setBusy(true);
    setError('');
    try {
      await portalApi('/login', { method: 'POST', body: {
        server: Number(fields.get('server')), username: fields.get('username'), password: fields.get('password'),
      } });
      event.target.reset();
      await onLogin();
    } catch (error) {
      setError(error.message);
    } finally {
      setBusy(false);
    }
  }

  return <main className="login-layout">
    <aside className="login-rail">
      <Brand label="媒体工作台" />
      <div className="film-art" aria-hidden="true"><div className="film-frame"><Play size={60} strokeWidth={1.2} /></div></div>
    </aside>
    <div className="login-main">
      <div className="login-theme"><ThemeButton {...theme} /></div>
      <form className="login-form" onSubmit={submit}>
        <h1>登录 pley302</h1>
        <p className="muted login-description">使用媒体服务器账号或本地管理员账号登录。</p>
        <Field label="账号来源"><select name="server" required disabled={busy || !available}>
          {!available && <option value="">{sources.loading ? '正在加载…' : '暂无可选账号来源'}</option>}
          {servers.map((server) => <option key={server.port} value={server.port}>{server.name}</option>)}
          {local && <option value="0">本地账号</option>}
        </select></Field>
        <Field label="登录用户名"><input name="username" required autoComplete="username" maxLength={128} disabled={busy} /></Field>
        <Field label="密码"><input name="password" type="password" autoComplete="current-password" disabled={busy} /></Field>
        <Feedback>{error || sources.error || (!sources.loading && !available && '暂无可登录的账号来源，请联系管理员。')}</Feedback>
        {sources.error && <Button onClick={sources.refresh}>重新加载账号来源</Button>}
        <Button variant="primary" type="submit" disabled={busy || sources.loading || !available}>
          {busy ? '正在登录…' : '登录'}<ArrowRight size={17} aria-hidden="true" />
        </Button>
      </form>
    </div>
  </main>;
}

export function PortalApp() {
  const theme = useTheme();
  const [profile, setProfile] = useState(undefined);
  const [page, setPage] = useState('watch');
  const [error, setError] = useState('');
  const [submitted, setSubmitted] = useState(new Set());
  const [catalog, setCatalog] = useState({ tab: 'trending', q: '', page: 1 });
  const [requestPage, setRequestPage] = useState(1);

  const load = useCallback(async (path, options) => {
    try {
      return await portalApi(path, options);
    } catch (error) {
      if (error.status === 401 && !options?.signal?.aborted) {
        setProfile(null);
        setPage('watch');
        setError('');
        setCatalog({ tab: 'trending', q: '', page: 1 });
        setRequestPage(1);
        setSubmitted(new Set());
      }
      throw error;
    }
  }, []);

  const enter = useCallback(async (afterLogin = false, signal) => {
    const user = await portalApi('/me', { signal });
    if (signal?.aborted) return;
    const adminHome = user.role === 'admin' && (afterLogin || !user.media || location.pathname === '/');
    const home = adminHome ? '/admin' : '/portal';
    if (location.pathname !== home) location.replace(home);
    else setProfile(user);
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    enter(false, controller.signal).catch(() => {
      if (!controller.signal.aborted) setProfile(null);
    });
    return () => controller.abort();
  }, [enter]);

  async function logout() {
    try {
      await portalApi('/logout', { method: 'POST' });
      location.replace('/');
    } catch (error) {
      setError(error.message);
    }
  }

  const remember = useCallback((keys) => setSubmitted((previous) => {
    if (keys.every((key) => previous.has(key))) return previous;
    return new Set([...previous, ...keys]);
  }), []);

  if (profile === undefined) return <p className="boot" role="status">正在检查登录状态…</p>;
  if (!profile) return <Login onLogin={() => enter(true)} theme={theme} />;
  const groups = profile.provider === 'guangya'
    ? [{ items: navigation[0].items.filter((item) => item.id !== 'account') }]
    : navigation;

  return <Shell label="用户面板" groups={groups} page={page} onNavigate={(next) => { setError(''); setPage(next); }}
    profile={profile} theme={theme} link={profile.role === 'admin' ? adminLink : undefined} onLogout={logout}>
    <Feedback>{error}</Feedback>
    {page === 'watch' && <Watch load={load} />}
    {page === 'catalog' && <Catalog load={load} query={catalog} onQuery={setCatalog} submitted={submitted} remember={remember} />}
    {page === 'requests' && <MyRequests load={load} page={requestPage} onPage={setRequestPage} remember={remember}
      onBrowse={() => setPage('catalog')} />}
    {page === 'account' && <Account profile={profile} onProfile={setProfile} load={load} />}
  </Shell>;
}

const dayLabel = new Intl.DateTimeFormat('zh-CN', { month: 'numeric', day: 'numeric' });

export function WatchTable({ recent, admin = false }) {
  if (!recent.length) return <Empty icon={Play}>
    {admin ? '暂无观影记录。' : '通过 pley302 播放影片后，观看记录会显示在这里。'}
  </Empty>;
  const columns = ['片名', '播放时间', '观看时长'];
  if (admin) columns.unshift('用户');
  return <Table columns={columns} label="最近播放">
    {recent.map((item, index) => <tr key={item.id ?? index}>
      {admin && <td>{item.username || '未显示用户名'}</td>}
      <td><strong>{item.title || '媒体 ' + item.item_id}</strong>{item.series && <small>{item.series}</small>}</td>
      <td><time>{new Date(item.started_at).toLocaleString()}</time></td><td className="tabular">{duration(item.watched)}</td>
    </tr>)}
  </Table>;
}

function Watch({ load }) {
  const resource = useResource(load, '/watch');
  return <>
    <PageHeading title="观影记录" description="查看你的观看时长、近 7 天的活动和最近播放。"
      actions={<Button icon={RefreshCw} onClick={resource.refresh} disabled={resource.loading}>刷新</Button>} />
    <ResourceState resource={resource} loading="正在读取观影记录…">{(data) => <>
      <div className="watch-overview">
        <div className="watch-metrics">
          <Metric label="累计观看" value={duration(data.watched)} icon={Clock3} />
          <Metric label="播放次数" value={data.sessions} icon={Play} />
        </div>
        <WatchChart weekly={data.weekly} />
      </div>
      <Panel title="最近播放"><WatchTable recent={data.recent} /></Panel>
    </>}</ResourceState>
  </>;
}

function WatchChart({ weekly }) {
  const amounts = new Map();
  for (const [start, watched] of weekly) {
    const day = new Date(start).toDateString();
    amounts.set(day, (amounts.get(day) ?? 0) + watched);
  }
  const today = new Date();
  const days = Array.from({ length: 7 }, (_, index) => {
    const date = new Date(today);
    date.setDate(date.getDate() - 6 + index);
    return { label: dayLabel.format(date), amount: amounts.get(date.toDateString()) ?? 0 };
  });
  const peak = Math.max(1, ...days.map(({ amount }) => amount));

  return <Panel title="近 7 天" className="chart-panel" actions={<span className="muted">观看时长</span>}>
    <ul className="watch-chart">{days.map(({ label, amount }, index) => <li key={label}>
      <span className="watch-value">{amount >= 60 ? Math.round(amount / 60) + ' 分' : amount + ' 秒'}</span>
      <div className="watch-track" aria-hidden="true"><div style={{ '--bar-height': (amount / peak) * 100 + '%' }} /></div>
      <span className={index === 6 ? 'watch-today' : ''}>{index === 6 ? '今天' : label}</span>
    </li>)}</ul>
  </Panel>;
}

export function Poster({ src }) {
  const [failed, setFailed] = useState(false);
  return src && !failed ? <img src={src} alt="" loading="lazy" referrerPolicy="no-referrer" onError={() => setFailed(true)} />
    : <span className="poster-fallback"><Film size={24} aria-hidden="true" /><span>暂无海报</span></span>;
}

const catalogTabs = { trending: '热门趋势', movie: '电影', tv: '电视剧' };

function Catalog({ load, query, onQuery, submitted, remember }) {
  const [text, setText] = useState(query.q);
  const [pending, setPending] = useState(new Set());
  const [error, setError] = useState('');
  const resource = useResource(load, '/catalog?' + new URLSearchParams(query));

  function browse(tab, q = '') {
    if (!q) setText('');
    setError('');
    onQuery({ tab, q, page: 1 });
    if (query.tab === tab && query.q === q && query.page === 1) resource.refresh();
  }

  async function submit(item) {
    const key = requestKey(item.kind, item.id);
    setError('');
    setPending((previous) => new Set(previous).add(key));
    try {
      await load('/requests', { method: 'POST', body: { kind: item.kind, tmdb_id: item.id } });
      remember([key]);
    } catch (error) {
      setError(error.message);
    } finally {
      setPending((previous) => {
        const next = new Set(previous);
        next.delete(key);
        return next;
      });
    }
  }

  return <>
    <PageHeading title="求片" description="按分类浏览或搜索片名，为想看的电影和剧集提交求片。" />
    <div className="catalog-toolbar">
      <div className="segments" role="group" aria-label="求片分类">{Object.entries(catalogTabs).map(([tab, label]) =>
        <button type="button" key={tab} aria-pressed={tab === query.tab} onClick={() => browse(tab)}>{label}</button>)}</div>
      <form className="search-form" onSubmit={(event) => { event.preventDefault(); if (text.trim()) browse('search', text.trim()); }}>
        <label className="search-field"><Search size={18} aria-hidden="true" />
          <input type="search" value={text} onChange={(event) => setText(event.target.value)} maxLength={120} required aria-label="搜索片名" placeholder="搜索片名" />
        </label>
        <Button type="submit" variant="primary">搜索</Button>
      </form>
    </div>
    {query.tab === 'search' && <h2 className="search-title">“{query.q}”的搜索结果</h2>}
    <Feedback>{error}</Feedback>
    <ResourceState resource={resource} loading="正在载入片单…">{(data) => <>
      {data.items.length ? <div className="poster-grid">{data.items.map((item) => {
        const key = requestKey(item.kind, item.id);
        const done = submitted.has(key);
        const busy = pending.has(key);
        return <article className="poster-card" key={key}>
          <div className="poster-image"><Poster key={item.poster} src={item.poster} /></div>
          <div className="poster-info">
            <h2 title={item.title}>{item.title}</h2>
            <p>{item.kind === 'tv' ? '电视剧' : '电影'}{item.year && ' · ' + item.year}</p>
            <Button icon={done || busy ? undefined : Plus} disabled={done || busy} aria-label={(done ? '已提交 ' : '求片 ') + item.title}
              onClick={() => submit(item)}>{done ? '已提交' : busy ? '提交中…' : '求片'}</Button>
          </div>
        </article>;
      })}</div> : <Panel title="片单"><Empty icon={Film}>暂无匹配的电影或电视剧。</Empty></Panel>}
      <Pagination page={data.page} pages={data.pages} disabled={resource.loading} onChange={(page) => onQuery({ ...query, page })} />
    </>}</ResourceState>
    <footer className="tmdb-credit">
      <a href="https://www.themoviedb.org/" aria-label="The Movie Database"><img alt="TMDB"
        src="https://www.themoviedb.org/assets/v4/logos/v2/blue_short-8e7b30f73a4020692ccca9c88bafe5dcb6f8a62a4c6bc55cd9ba82bb2cd95f6c.svg" /></a>
      <p>This product uses the TMDB API but is not endorsed or certified by TMDB.</p>
    </footer>
  </>;
}

function MyRequests({ load, page, onPage, remember, onBrowse }) {
  const resource = useResource(load, '/requests?page=' + page);
  useEffect(() => {
    if (resource.data) remember(resource.data.items.map((item) => requestKey(item.kind, item.tmdb_id)));
  }, [resource.data, remember]);

  return <>
    <PageHeading title="我的求片" description="跟踪已提交的求片与处理结果。" actions={<>
      <Button icon={RefreshCw} onClick={resource.refresh} disabled={resource.loading}>刷新</Button>
      <Button icon={Plus} variant="primary" onClick={onBrowse}>浏览片单</Button>
    </>} />
    <Panel title="求片进度">
      <ResourceState resource={resource} loading="正在读取求片…">{(data) => data.items.length
        ? <ul className="request-list">{data.items.map((item) => <li key={item.id}>
          <span className="request-poster"><Poster src={item.poster} /></span>
          <div><strong>{item.title}</strong><div className="muted">{new Date(item.created_at).toLocaleString()}</div>
            {item.note && <p>{item.note}</p>}</div>
          <RequestBadge status={item.status} />
        </li>)}</ul> : <Empty icon={ListVideo}>还没有求片记录。</Empty>}</ResourceState>
    </Panel>
    {resource.data && <Pagination page={resource.data.page} pages={requestPages(resource.data.total)} onChange={onPage} disabled={resource.loading} />}
  </>;
}
