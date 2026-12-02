import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Activity, ArrowRight, CheckCircle2, Clapperboard, Clock3, Cloud, Compass, Film,
  Heart, History as HistoryIcon, LayoutGrid, ListVideo, Play, Plus, RefreshCw, Search, Send, Server,
  Settings2, Sparkles, Tv, User,
} from 'lucide-react';
import {
  Badge, Brand, Button, DashedEmpty, Empty, Feedback, Field, Metric, PageHeading,
  Pagination, Panel, RequestBadge, ResourceState, Shell, Table, ThemeButton, duration,
  portalApi, useResource, useTheme,
} from './shared.jsx';
import { Account } from './account.jsx';
import {
  Favorites, LibraryShelf, MediaDetail, Notifications, PlaybackLines, Poster, RequestBoard, mediaKey,
} from './portal-features.jsx';

const navigation = [
  { label: '探索', items: [
    { id: 'home', label: '首页', icon: LayoutGrid },
    { id: 'discover', label: '发现', icon: Film },
    { id: 'favorites', label: '我的收藏', icon: Heart },
    { id: 'history', label: '观影历史', icon: HistoryIcon },
  ] },
  { label: '服务', items: [
    { id: 'requests', label: '求片', icon: ListVideo },
    { id: 'lines', label: '播放线路', icon: Server },
  ] },
  { label: '账户', items: [
    { id: 'account', label: '我的', icon: User },
  ] },
];

const adminLink = { href: '/admin', label: '管理控制台', icon: Settings2 };
const requestKey = (kind, id) => kind + ':' + id;
const requestPages = (total) => Math.max(1, Math.ceil(total / 30));
const shortDate = new Intl.DateTimeFormat('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit', hour12: false });
const dayLabel = new Intl.DateTimeFormat('zh-CN', { month: 'numeric', day: 'numeric' });

function Login({ onLogin, theme, adminOnly }) {
  const sources = useResource(portalApi, '/servers');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const servers = sources.data?.servers ?? [];
  const local = sources.data?.local_login;
  const available = adminOnly ? local : servers.length > 0;
  const chooseServer = !adminOnly && servers.length > 1;

  async function submit(event) {
    event.preventDefault();
    if (!available || busy) return;
    const fields = new FormData(event.currentTarget);
    const username = String(fields.get('username') ?? '').trim();
    if (!username) {
      setError('请输入登录用户名。');
      return;
    }
    setBusy(true);
    setError('');
    try {
      await portalApi('/login', { method: 'POST', body: {
        server: adminOnly ? 0 : chooseServer ? Number(fields.get('server')) : servers[0].port,
        username, password: fields.get('password'),
      } });
      event.target.reset();
      await onLogin();
    } catch (error) {
      setError(error.message);
    } finally {
      setBusy(false);
    }
  }

  return <main className="login-shell">
    <header className="login-header">
      <Brand label="PRIVATE MEDIA PROXY" />
      <ThemeButton {...theme} />
    </header>
    <div className="login-center">
      <div className="login-intro">
        <p className="page-eyebrow">{adminOnly ? 'ADMIN CONSOLE' : 'USER PORTAL'}</p>
        <h1>{adminOnly ? '本地管理员登录' : '欢迎回来'}</h1>
        <p className="login-description">{adminOnly ? '使用 pley302 本地管理员账号登录。'
          : servers.length === 1 ? '使用 ' + servers[0].name + ' 账号登录。' : '使用媒体服务器账号登录。'}</p>
      </div>
      <div className="login-card">
        <form className="login-form" noValidate onSubmit={submit}>
          {chooseServer && <Field label="媒体服务器"><select name="server" required disabled={busy}>
            {servers.map((server) => <option key={server.port} value={server.port}>{server.name}</option>)}
          </select></Field>}
          <Field label="用户名"><input name="username" required autoComplete="username" maxLength={128} disabled={busy} placeholder="请输入您的登录用户名" /></Field>
          <Field label="密码"><input name="password" type="password" autoComplete="current-password" disabled={busy} placeholder="请输入密码" /></Field>
          <Feedback>{error || sources.error || (!sources.loading && !available && (adminOnly
            ? '当前未配置本地管理员。' : '暂无可登录的媒体服务器，请联系管理员。'))}</Feedback>
          {sources.error && <Button onClick={sources.refresh}>重新加载登录设置</Button>}
          <Button variant="dark" type="submit" className="login-submit" disabled={busy || sources.loading || !available}>
            {busy ? '正在登录…' : '登录'}<ArrowRight size={17} aria-hidden="true" />
          </Button>
        </form>
        {(adminOnly || local) && <a className="login-switch" href={adminOnly ? '/' : '/admin/login'}>
          {adminOnly ? '返回用户登录' : '本地管理员登录'}
        </a>}
      </div>
    </div>
  </main>;
}

export function PortalApp() {
  const adminOnly = location.pathname === '/admin/login';
  const theme = useTheme();
  const [profile, setProfile] = useState(undefined);
  const [page, setPage] = useState('home');
  const [error, setError] = useState('');
  const [submitted, setSubmitted] = useState(new Set());
  const [catalog, setCatalog] = useState({ tab: 'trending', q: '', page: 1 });
  const [requestPage, setRequestPage] = useState(1);
  const [requestVersion, setRequestVersion] = useState(0);
  const [favoriteVersion, setFavoriteVersion] = useState(0);
  const [selectedMedia, setSelectedMedia] = useState(null);

  const load = useCallback(async (path, options) => {
    try {
      return await portalApi(path, options);
    } catch (error) {
      if (error.status === 401 && !options?.signal?.aborted) {
        setProfile(null);
        setPage('home');
        setError('');
        setCatalog({ tab: 'trending', q: '', page: 1 });
        setRequestPage(1);
        setSubmitted(new Set());
        setSelectedMedia(null);
      }
      throw error;
    }
  }, []);

  const enter = useCallback(async (afterLogin = false, signal) => {
    const user = await portalApi('/me', { signal });
    if (signal?.aborted) return;
    if (adminOnly) {
      if (user.role === 'admin') location.replace('/admin');
      else setProfile(null);
      return;
    }
    const adminHome = user.role === 'admin' && (afterLogin || !user.media || location.pathname === '/');
    const home = adminHome ? '/admin' : '/portal';
    if (location.pathname !== home) location.replace(home);
    else setProfile(user);
  }, [adminOnly]);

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

  const recordRequest = useCallback((item) => {
    remember([requestKey(item.kind, item.id)]);
    setRequestVersion((version) => version + 1);
  }, [remember]);

  const refreshFavorites = () => setFavoriteVersion((version) => version + 1);

  if (profile === undefined) return <p className="boot" role="status">正在检查登录状态…</p>;
  if (!profile) return <Login onLogin={() => enter(true)} theme={theme} adminOnly={adminOnly} />;

  return <Shell label="用户面板" groups={navigation} page={page} onNavigate={(next) => { setError(''); setPage(next); }}
    profile={profile} theme={theme} tools={<Notifications load={load} onRequests={() => setPage('requests')} />}
    link={profile.role === 'admin' ? adminLink : undefined} onLogout={logout}>
    <Feedback>{error}</Feedback>
    {page === 'home' && <Home profile={profile} load={load} requestVersion={requestVersion} remember={remember} onNavigate={setPage} onSelect={setSelectedMedia} />}
    {page === 'discover' && <Discover load={load} query={catalog} onQuery={setCatalog} submitted={submitted} onSelect={setSelectedMedia} />}
    {page === 'favorites' && <Favorites load={load} version={favoriteVersion} onSelect={setSelectedMedia} onChange={refreshFavorites} />}
    {page === 'lines' && <PlaybackLines load={load} />}
    {page === 'history' && <PlaybackHistory load={load} />}
    {page === 'requests' && <RequestWorkspace load={load} page={requestPage} onPage={setRequestPage}
      submitted={submitted} remember={remember} version={requestVersion} onRequest={recordRequest} onSelect={setSelectedMedia} />}
    {page === 'account' && <Account profile={profile} onProfile={setProfile} load={load} />}
    {selectedMedia && <MediaDetail key={mediaKey(selectedMedia)} item={selectedMedia} submitted={submitted} load={load}
      onClose={() => setSelectedMedia(null)} onFavorite={refreshFavorites} onRequest={recordRequest} />}
  </Shell>;
}

export function WatchTable({ recent, admin = false }) {
  if (!recent.length) return <div className="panel-body">
    <DashedEmpty icon={HistoryIcon} title={admin ? '当前没有观影记录' : '当前没有观影历史'}
      description={admin ? '当用户通过 pley302 播放影片后，记录会显示在这里。' : '通过 pley302 播放影片后，观看记录会显示在这里。'} />
  </div>;
  const columns = ['片名', '播放时间', '观看时长'];
  if (admin) columns.unshift('用户');
  return <Table columns={columns} label="最近播放">
    {recent.map((item, index) => <tr key={item.id ?? index}>
      {admin && <td>{item.username || '未显示用户名'}</td>}
      <td><strong>{item.title || '媒体 ' + item.item_id}</strong>{item.series && <small>{item.series}</small>}</td>
      <td><time>{new Date(item.started_at).toLocaleString()}</time></td>
      <td className="tabular">{duration(item.watched)}</td>
    </tr>)}
  </Table>;
}

function Home({ profile, load, requestVersion, remember, onNavigate, onSelect }) {
  const watch = useResource(load, '/watch');
  const requests = useResource(load, '/requests?page=1&version=' + requestVersion);
  const library = useResource(load, '/library');

  useEffect(() => {
    if (requests.data) remember(requests.data.items.map((item) => requestKey(item.kind, item.tmdb_id)));
  }, [requests.data, remember]);

  const watchData = watch.data;
  const reqItems = requests.data?.items ?? [];
  const pendingCount = reqItems.filter((item) => item.status === 'pending' || item.status === 'approved').length;
  const fulfilledCount = reqItems.filter((item) => item.status === 'fulfilled').length;
  const weekTotal = (watchData?.weekly ?? []).reduce((sum, [, watched]) => sum + watched, 0);
  const lastPlay = watchData?.recent?.[0]?.started_at ? shortDate.format(new Date(watchData.recent[0].started_at)) : '暂无记录';
  const account = profile.account;

  return <>
    <PageHeading eyebrow="HOME" title="首页"
      actions={<Button variant="primary" icon={Sparkles} onClick={() => onNavigate('discover')}>发现挑片</Button>} />
    <div className="metric-row metric-row--4">
      <Metric label="电影收录" value={library.data?.movie_count?.toLocaleString('zh-CN') ?? '—'} icon={Film} tone="sky" />
      <Metric label="剧集收录" value={library.data?.series_count?.toLocaleString('zh-CN') ?? '—'} icon={Tv} tone="emerald" />
      <Metric label="我的求片" value={requests.data ? requests.data.total : '—'} icon={ListVideo} tone="violet" />
      <Metric label="累计观看" value={watchData ? duration(watchData.watched) : '—'} icon={Clock3} tone="amber" />
    </div>
    <div className="bento-grid bento-grid--3">
      <Panel title="账号状态" tone="emerald" seamless>
        <div className="panel-body">
          <div className="pill-row">
            <Badge tone="success">主站 正常</Badge>
            <Badge tone={library.error ? 'warning' : library.data ? 'success' : 'neutral'}>
              {profile.server || '媒体库'}{library.error ? ' 暂不可用' : library.data ? ' 在线' : ''}
            </Badge>
            <Badge tone={account ? 'info' : 'warning'}>{account ? '115 已绑定' : '待绑定 115'}</Badge>
          </div>
          <div className="info-tiles">
            <div className="info-tile">
              <span className="info-tile-label"><User size={14} aria-hidden="true" />当前用户</span>
              <strong>{profile.username}</strong>
            </div>
            <div className="info-tile">
              <span className="info-tile-label"><Cloud size={14} aria-hidden="true" />115 目录</span>
              <strong title={account?.folder}>{account?.folder || '未配置'}</strong>
            </div>
            <div className="info-tile">
              <span className="info-tile-label"><Clock3 size={14} aria-hidden="true" />近 7 天播放</span>
              <strong className="tabular">{watchData ? duration(weekTotal) : '—'}</strong>
            </div>
            <div className="info-tile">
              <span className="info-tile-label"><Play size={14} aria-hidden="true" />上次播放</span>
              <strong className="tabular">{lastPlay}</strong>
            </div>
          </div>
        </div>
      </Panel>
      <Panel title="我的事项" tone="amber" seamless>
        <div className="panel-body">
          <div className="matter-grid">
            <div className="matter-card">
              <p>待处理求片</p>
              <div className="matter-foot">
                <strong>{requests.data ? pendingCount : '—'}</strong>
                <Badge tone={pendingCount ? 'warning' : 'neutral'}>{pendingCount ? '跟进中' : '已清空'}</Badge>
              </div>
            </div>
            <div className="matter-card">
              <p>已完成求片</p>
              <div className="matter-foot">
                <strong>{requests.data ? fulfilledCount : '—'}</strong>
                <Badge tone={fulfilledCount ? 'success' : 'neutral'}>{fulfilledCount ? '已入库' : '暂无'}</Badge>
              </div>
            </div>
          </div>
        </div>
      </Panel>
      <Panel title="快捷动作" tone="amber" seamless>
        <div className="panel-body">
          <div className="quick-actions">
            <button type="button" className="quick-action quick-action--sky" onClick={() => onNavigate('discover')}>
              <span className="quick-action-icon" aria-hidden="true"><Compass size={16} /></span>
              <span>发现挑片</span>
            </button>
            <button type="button" className="quick-action quick-action--amber" onClick={() => onNavigate('requests')}>
              <span className="quick-action-icon" aria-hidden="true"><ListVideo size={16} /></span>
              <span>求片工作台</span>
            </button>
            <button type="button" className="quick-action quick-action--emerald" onClick={() => onNavigate('history')}>
              <span className="quick-action-icon" aria-hidden="true"><HistoryIcon size={16} /></span>
              <span>观影历史</span>
            </button>
            <button type="button" className="quick-action quick-action--violet" onClick={() => onNavigate('account')}>
              <span className="quick-action-icon" aria-hidden="true"><User size={16} /></span>
              <span>账户与 115</span>
            </button>
            <button type="button" className="quick-action quick-action--sky" onClick={() => onNavigate('lines')}>
              <span className="quick-action-icon" aria-hidden="true"><Server size={16} /></span>
              <span>连接线路</span>
            </button>
          </div>
        </div>
      </Panel>
    </div>

    <LibraryShelf resource={library} onSelect={onSelect} />
  </>;
}

const catalogTabs = { trending: '全部热门', movie: '电影', tv: '电视剧' };

function Discover({ load, query, onQuery, submitted, onSelect }) {
  const [text, setText] = useState(query.q);
  const resource = useResource(load, '/catalog?' + new URLSearchParams(query));

  function browse(tab, q = '') {
    if (!q) setText('');
    onQuery({ tab, q, page: 1 });
    if (query.tab === tab && query.q === q && query.page === 1) resource.refresh();
  }

  const sectionTitle = query.tab === 'search' ? `“${query.q}”的搜索结果`
    : query.tab === 'movie' ? '热播电影'
    : query.tab === 'tv' ? '热播剧集'
    : '热门趋势';

  return <>
    <PageHeading eyebrow="DISCOVER" title="发现" />
    <form className="toolbar-card" onSubmit={(event) => { event.preventDefault(); if (text.trim()) browse('search', text.trim()); }}>
      <label className="search-field"><Search size={18} aria-hidden="true" />
        <input type="search" value={text} onChange={(event) => setText(event.target.value)} maxLength={120}
          aria-label="搜索片名" placeholder="搜索电影、剧集标题…" />
      </label>
      <Button type="submit" variant="primary" icon={Search}>搜索</Button>
      <select aria-label="筛选媒体分类" value={query.tab === 'search' ? 'trending' : query.tab}
        onChange={(event) => browse(event.target.value)}>
        {Object.entries(catalogTabs).map(([tab, label]) => <option key={tab} value={tab}>{label}</option>)}
      </select>
    </form>

    <div className="section-head">
      <h2>{sectionTitle}</h2>
      {query.tab === 'search' && <Button variant="ghost" onClick={() => browse('trending')}>返回热门</Button>}
    </div>

    <ResourceState resource={resource} loading="正在载入片单…">{(data) => <>
      {data.items.length ? <div className="discover-grid">{data.items.map((item) => {
        const key = requestKey(item.kind, item.id);
        const done = submitted.has(key);
        return <button type="button" className="discover-card" key={key} onClick={() => onSelect(item)}>
          <div className="discover-poster">
            <Poster key={item.poster} src={item.poster} />
            <span className={`discover-badge ${done ? 'discover-badge--done' : ''}`}>
              {done ? '已求片' : item.kind === 'tv' ? '剧集' : '电影'}
            </span>
          </div>
          <span className="discover-title" title={item.title}>{item.title}</span>
          <span className="discover-year">{item.year || (item.kind === 'tv' ? '电视剧' : '电影')}</span>
        </button>;
      })}</div> : <DashedEmpty icon={Film} title="暂无匹配的电影或电视剧" description="尝试更换关键词或切换分类浏览。" />}
      <Pagination page={data.page} pages={data.pages} disabled={resource.loading} onChange={(page) => onQuery({ ...query, page })} />
    </>}</ResourceState>

    <footer className="tmdb-credit">
      <a href="https://www.themoviedb.org/" aria-label="The Movie Database"><img alt="TMDB"
        src="https://www.themoviedb.org/assets/v4/logos/v2/blue_short-8e7b30f73a4020692ccca9c88bafe5dcb6f8a62a4c6bc55cd9ba82bb2cd95f6c.svg" /></a>
      <p>This product uses the TMDB API but is not endorsed or certified by TMDB.</p>
    </footer>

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

  return <Panel title="近 7 天观看趋势" className="chart-panel" actions={<span className="muted">观看时长</span>}>
    <ul className="watch-chart">{days.map(({ label, amount }, index) => <li key={label}>
      <span className="watch-value">{amount >= 60 ? Math.round(amount / 60) + ' 分' : amount + ' 秒'}</span>
      <div className="watch-track" aria-hidden="true"><div style={{ '--bar-height': (amount / peak) * 100 + '%' }} /></div>
      <span className={index === 6 ? 'watch-today' : ''}>{index === 6 ? '今天' : label}</span>
    </li>)}</ul>
  </Panel>;
}

function PlaybackHistory({ load }) {
  const resource = useResource(load, '/watch');
  const [kind, setKind] = useState('all');

  return <>
    <PageHeading eyebrow="PLAYBACK HISTORY" title="观影历史"
      actions={<Button variant="primary" icon={RefreshCw} onClick={resource.refresh} disabled={resource.loading}>刷新</Button>} />
    <div className="toolbar-card">
      <select aria-label="筛选媒体类型" value={kind} onChange={(event) => setKind(event.target.value)}>
        <option value="all">全部内容</option>
        <option value="movie">仅电影</option>
        <option value="tv">仅剧集</option>
      </select>
    </div>
    <ResourceState resource={resource} loading="正在读取观影历史…">{(data) => {
      const recent = data.recent ?? [];
      const movies = recent.filter((item) => !item.series);
      const episodes = recent.filter((item) => Boolean(item.series));
      const filtered = kind === 'movie' ? movies : kind === 'tv' ? episodes : recent;
      const last = recent[0]?.started_at ? shortDate.format(new Date(recent[0].started_at)) : '—';
      return <>
        <div className="metric-row metric-row--4">
          <Metric label="历史条目" value={recent.length} icon={HistoryIcon} tone="sky" />
          <Metric label="电影历史" value={movies.length} icon={Film} tone="sky" />
          <Metric label="剧集历史" value={episodes.length} icon={Clapperboard} tone="sky" />
          <Metric label="最近播放" value={last} icon={Clock3} tone="sky" />
        </div>
        <WatchChart weekly={data.weekly} />
        <div className="section-head"><h2>播放时间线</h2></div>
        <Panel title="最近播放记录"><WatchTable recent={filtered} /></Panel>
      </>;
    }}</ResourceState>
  </>;
}

function RequestWorkspace({ load, page, onPage, submitted, remember, version, onRequest, onSelect }) {
  const [text, setText] = useState('');
  const [kindFilter, setKindFilter] = useState('all');
  const [searchTerm, setSearchTerm] = useState('');
  const [selected, setSelected] = useState(null);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState(null);

  const tickets = useResource(load, '/requests?' + new URLSearchParams({ page, version }));
  const searchKey = searchTerm ? '/catalog?' + new URLSearchParams({ tab: 'search', q: searchTerm, page: 1 }) : null;
  const searchRes = useResource(load, searchKey);

  useEffect(() => {
    if (tickets.data) remember(tickets.data.items.map((item) => requestKey(item.kind, item.tmdb_id)));
  }, [tickets.data, remember]);

  const results = useMemo(() => {
    const items = searchRes.data?.items ?? [];
    if (kindFilter === 'all') return items;
    return items.filter((item) => item.kind === kindFilter);
  }, [searchRes.data, kindFilter]);

  const ticketItems = tickets.data?.items ?? [];
  const pendingCount = ticketItems.filter((item) => item.status === 'pending').length;
  const approvedCount = ticketItems.filter((item) => item.status === 'approved').length;
  const fulfilledCount = ticketItems.filter((item) => item.status === 'fulfilled').length;

  function doSearch(event) {
    event.preventDefault();
    const q = text.trim();
    if (!q) return;
    setFeedback(null);
    setSelected(null);
    if (q === searchTerm) searchRes.refresh();
    else setSearchTerm(q);
  }

  async function submitSelected() {
    if (!selected) return;
    setBusy(true);
    setFeedback(null);
    try {
      const response = await load('/requests', { method: 'POST', body: { kind: selected.kind, tmdb_id: selected.id } });
      onRequest(selected);
      setFeedback({ tone: 'success', message: response.joined ? '已加入现有求片。' : `已提交「${selected.title}」的求片申请。` });
    } catch (err) {
      setFeedback({ tone: 'error', message: err.message });
    } finally {
      setBusy(false);
    }
  }

  const selectedKey = selected ? requestKey(selected.kind, selected.id) : null;
  const selectedDone = selectedKey ? submitted.has(selectedKey) : false;

  return <>
    <PageHeading eyebrow="REQUEST WORKSPACE" title="求片"
      actions={<Button variant="ghost" icon={RefreshCw} onClick={tickets.refresh} disabled={tickets.loading}>刷新进度</Button>} />
    <form className="toolbar-card" onSubmit={doSearch}>
      <label className="search-field"><Search size={18} aria-hidden="true" />
        <input type="search" value={text} onChange={(event) => setText(event.target.value)} maxLength={120}
          aria-label="搜索电影或剧集" placeholder="搜索电影、剧集，例如：沙丘 / Dark / The Batman" />
      </label>
      <Button type="submit" variant="primary" icon={Search} disabled={searchRes.loading}>搜索</Button>
      <select aria-label="筛选类型" value={kindFilter} onChange={(event) => setKindFilter(event.target.value)}>
        <option value="all">全部类型</option>
        <option value="movie">电影</option>
        <option value="tv">电视剧</option>
      </select>
    </form>

    <div className="metric-row metric-row--4">
      <Metric label="我的求片" value={tickets.data ? tickets.data.total : '—'} icon={ListVideo} tone="amber" />
      <Metric label="待审批" value={tickets.data ? pendingCount : '—'} icon={Search} tone="emerald" />
      <Metric label="已通过" value={tickets.data ? approvedCount : '—'} icon={Activity} tone="sky" />
      <Metric label="已完成" value={tickets.data ? fulfilledCount : '—'} icon={CheckCircle2} tone="violet" />
    </div>

    {feedback && <div className="workspace-feedback"><Feedback tone={feedback.tone}>{feedback.message}</Feedback></div>}

    <div className="workspace-split">
      <Panel title="TMDB 搜索结果" tone="amber" seamless>
        <div className="panel-body">
          {!searchTerm ? <DashedEmpty icon={Search} title="先搜索，再发起求片" description="在上方输入片名搜索 TMDB 片库，点击结果即可预览并提交。" />
            : <ResourceState resource={searchRes} loading="正在搜索 TMDB 片库…">{() => results.length
              ? <div className="result-grid">{results.map((item) => {
                const key = requestKey(item.kind, item.id);
                const active = selectedKey === key;
                return <button type="button" key={key} className={`result-item ${active ? 'result-item--active' : ''}`}
                  onClick={() => setSelected(item)}>
                  <span className="result-thumb"><Poster src={item.poster} /></span>
                  <span className="result-meta">
                    <strong title={item.title}>{item.title}</strong>
                    <small>{item.kind === 'tv' ? '电视剧' : '电影'}{item.year && ' · ' + item.year}</small>
                  </span>
                </button>;
              })}</div>
              : <DashedEmpty icon={Film} title="没有找到匹配结果" description="请尝试其他关键词或切换类型筛选。" />}</ResourceState>}
        </div>
      </Panel>

      <Panel title="选中资源" tone="sky" seamless>
        <div className="panel-body">
          {!selected ? <DashedEmpty icon={Send} title="尚未选择资源" description="从左侧搜索结果中点击任意影片即可发起求片。" />
            : <div className="selected-preview">
              <button type="button" className="selected-poster media-preview-button" aria-label={'查看详情 ' + selected.title}
                onClick={() => onSelect(selected)}><Poster key={selected.poster} src={selected.poster} /></button>
              <div className="selected-details">
                <h3>{selected.title}</h3>
                <div className="actions">
                  <Badge tone="info">{selected.kind === 'tv' ? '电视剧' : '电影'}</Badge>
                  {selected.year && <Badge>{selected.year}</Badge>}
                  {selectedDone && <Badge tone="success">已提交</Badge>}
                </div>
                <p className="muted">提交后可在下方列表实时查看审核与入库状态。</p>
                <Button variant="primary" icon={selectedDone ? CheckCircle2 : Send} disabled={selectedDone || busy} onClick={submitSelected}>
                  {selectedDone ? '已提交求片' : busy ? '提交中…' : '发起求片'}
                </Button>
              </div>
            </div>}
        </div>
      </Panel>
    </div>

    <div className="settings-stack">
      <RequestBoard load={load} version={version} onJoin={onRequest} />

      <Panel title="我的求片记录" tone="violet" seamless>
        <ResourceState resource={tickets} loading="正在读取求片记录…">{(data) => data.items.length
          ? <ul className="request-list">{data.items.map((item) => <li key={item.id}>
            <span className="request-poster"><Poster src={item.poster} /></span>
            <div><strong>{item.title}</strong><div className="muted">
              {item.joined ? '同求 · ' : ''}{item.support_count ?? 0} 人支持 · {new Date(item.created_at).toLocaleString()}</div>
              {item.note && <p>{item.note}</p>}</div>
            <RequestBadge status={item.status} />
          </li>)}</ul>
          : <div className="panel-body"><DashedEmpty icon={ListVideo} title="还没有求片记录" description="在上方搜索想看的电影或剧集即可发起求片。" /></div>}</ResourceState>
      </Panel>
    </div>
    {tickets.data && <Pagination page={tickets.data.page} pages={requestPages(tickets.data.total)} disabled={tickets.loading} onChange={onPage} />}
  </>;
}
