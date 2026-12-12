import { SelectMenu } from './select-menu.jsx';
import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  ArrowRight, CalendarDays, CheckCircle2, Clapperboard, Clock3, Cloud, Film,
  Heart, History as HistoryIcon, LayoutGrid, ListVideo, Play, RefreshCw, Search, Send, Server,
  Settings2, Sparkles, Tv, User,
} from 'lucide-react';
import {
  Badge, Brand, Button, DashedEmpty, Feedback, Field, Metric, PageHeading,
  Pagination, Panel, RequestBadge, ResourceState, Shell, Table, ThemeButton, duration,
  portalApi, useResource, useTheme,
} from './shared.jsx';
import { AutomationStatus, Calendar, RequestDownloads } from './media-automation.jsx';
import { WatchCharts, WatchPeriod, summarizeWatchDays } from './watch-charts.jsx';
import { Account } from './account.jsx';
import { PortalCache, useCachedPortalResource } from './portal-cache.jsx';
import {
  Favorites, LibraryShelf, MediaDetail, Notifications, PlaybackLines, Poster, RequestBoard, mediaKey,
} from './portal-features.jsx';

const navigation = [
  { label: '探索', items: [
    { id: 'home', label: '首页', icon: LayoutGrid },
    { id: 'discover', label: '发现', icon: Film },
    { id: 'favorites', label: '我的收藏', shortLabel: '收藏', icon: Heart },
    { id: 'history', label: '观影历史', shortLabel: '历史', icon: HistoryIcon },
  ] },
  { label: '服务', items: [
    { id: 'requests', label: '求片', icon: ListVideo },
    { id: 'calendar', label: '追剧日历', shortLabel: '日历', icon: CalendarDays },
    { id: 'lines', label: '播放线路', shortLabel: '线路', icon: Server },
  ] },
  { label: '账户', items: [
    { id: 'account', label: '我的', icon: User },
  ] },
];

const adminLink = { href: '/admin', label: '管理控制台', icon: Settings2 };
const requestKey = (kind, id) => kind + ':' + id;
const requestPages = (total) => Math.max(1, Math.ceil(total / 30));
const shortDate = new Intl.DateTimeFormat('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit', hour12: false });

export function SetupApp() {
  const theme = useTheme();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);

  async function submit(event) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const password = fields.get('password');
    if (password !== fields.get('confirmation')) {
      setError('两次输入的密码不一致。');
      return;
    }
    setError('');
    setBusy(true);
    try {
      await portalApi('/setup', { method: 'POST', body: {
        code: fields.get('code'), username: fields.get('username'), password,
      } });
      location.replace('/admin/login');
    } catch (error) {
      if (error.status === 409) {
        location.replace('/admin/login');
        return;
      }
      setError(error.message);
      setBusy(false);
    }
  }

  return <main className="login-shell">
    <header className="login-header">
      <Brand label="管理控制台" />
      <ThemeButton {...theme} />
    </header>
    <div className="login-stage">
      <section className="login-pitch">
        <h1>初始化映渡</h1>
        <p className="login-description">创建本地管理员后，登录管理控制台添加媒体服务器和网盘。</p>
      </section>
      <div className="login-card">
        <div className="login-card-head"><h2>创建管理员</h2></div>
        <form className="login-form" onSubmit={submit}>
          <Field label="初始化码" hint="在映渡本次启动的终端或容器日志中查看。">
            <input name="code" type="password" required autoComplete="off" disabled={busy} />
          </Field>
          <Field label="用户名">
            <input name="username" required autoComplete="username" defaultValue="admin" maxLength={128} disabled={busy} />
          </Field>
          <Field label="密码" hint="至少 12 个字符。">
            <input name="password" type="password" required autoComplete="new-password" minLength={12} maxLength={1024} disabled={busy} />
          </Field>
          <Field label="确认密码">
            <input name="confirmation" type="password" required autoComplete="new-password" maxLength={1024} disabled={busy} />
          </Field>
          <Feedback>{error}</Feedback>
          <Button variant="dark" type="submit" className="login-submit" disabled={busy}>
            {busy ? '正在初始化…' : '创建并前往登录'}<ArrowRight size={16} aria-hidden="true" />
          </Button>
        </form>
      </div>
    </div>
  </main>;
}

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
      <Brand label={adminOnly ? '管理控制台' : '用户面板'} />
      <ThemeButton {...theme} />
    </header>
    <div className="login-stage">
      <section className="login-pitch">
        <p className="page-eyebrow">{adminOnly ? 'ADMIN CONSOLE' : 'MEDIA PORTAL'}</p>
        <h1>{adminOnly ? '本地管理员登录' : '轻盈直连，专注观影'}</h1>
        <p className="login-description">
          {adminOnly ? '使用映渡的本地管理员账号进入控制台，管理服务器、网盘主号与全站运行状态。'
            : servers.length === 1 ? `使用你的 ${servers[0].name} 账号登录，探索片库、追踪新剧与管理个人网盘播放直链。`
              : '使用媒体服务器账号登录，探索片库、发起求片并管理个人网盘播放直链。'}
        </p>
        <div className="login-highlights" aria-hidden="true">
          <span>302 直链加速</span>
          <span>个人网盘绑定</span>
          <span>追剧与求片</span>
        </div>
      </section>
      <div className="login-card">
        <div className="login-card-head">
          <h2>{adminOnly ? '管理员认证' : '账号登录'}</h2>
          <p className="muted">{adminOnly ? '输入本地管理员凭据' : '请输入媒体服务器用户名与密码'}</p>
        </div>
        <form className="login-form" noValidate onSubmit={submit}>
          {chooseServer && <Field label="媒体服务器"><SelectMenu name="server" disabled={busy} options={servers.map(({ port, name }) => [port, name])} /></Field>}
          <Field label="用户名"><input name="username" required autoComplete="username" maxLength={128} disabled={busy} placeholder="请输入登录用户名" /></Field>
          <Field label="密码"><input name="password" type="password" autoComplete="current-password" disabled={busy} placeholder="请输入密码" /></Field>
          <Feedback>{error || sources.error || (!sources.loading && !available && (adminOnly
            ? '当前未配置本地管理员。' : '暂无可登录的媒体服务器，请联系管理员。'))}</Feedback>
          {sources.error && <Button onClick={sources.refresh}>重新加载登录设置</Button>}
          <Button variant="dark" type="submit" className="login-submit" disabled={busy || sources.loading || !available}>
            {busy ? '正在登录…' : '继续'}<ArrowRight size={16} aria-hidden="true" />
          </Button>
        </form>
        {(adminOnly || local) && <div className="login-footer">
          <a className="login-switch" href={adminOnly ? '/' : '/admin/login'}>
            {adminOnly ? '返回用户登录' : '切换本地管理员登录'}
          </a>
        </div>}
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
  const groups = navigation;

  return <PortalCache><Shell layout="topnav" label="用户面板" groups={groups} page={page} onNavigate={(next) => { setError(''); setPage(next); }}
    profile={profile} theme={theme} tools={<Notifications load={load} onRequests={() => setPage('requests')} />}
    link={profile.role === 'admin' ? adminLink : undefined} onLogout={logout}>
    <Feedback>{error}</Feedback>
    {page === 'home' && <Home profile={profile} load={load} requestVersion={requestVersion} remember={remember} onNavigate={setPage} onSelect={setSelectedMedia} />}
    {page === 'discover' && <Discover load={load} query={catalog} onQuery={setCatalog} submitted={submitted} onSelect={setSelectedMedia} />}
    {page === 'favorites' && <Favorites load={load} version={favoriteVersion} onSelect={setSelectedMedia} onChange={refreshFavorites} />}
    {page === 'lines' && <PlaybackLines load={load} />}
    {page === 'calendar' && <Calendar load={load} favoriteVersion={favoriteVersion} onSelect={setSelectedMedia} />}
    {page === 'history' && <PlaybackHistory load={load} />}
    {page === 'requests' && <RequestWorkspace load={load} page={requestPage} onPage={setRequestPage}
      submitted={submitted} remember={remember} version={requestVersion} onRequest={recordRequest} onSelect={setSelectedMedia} />}
    {page === 'account' && <Account profile={profile} onProfile={setProfile} load={load} />}
    {selectedMedia && <MediaDetail key={mediaKey(selectedMedia)} item={selectedMedia} submitted={submitted} load={load}
      onClose={() => setSelectedMedia(null)} onFavorite={refreshFavorites} onRequest={recordRequest} />}
  </Shell></PortalCache>;
}

export function WatchTable({ recent, admin = false }) {
  if (!recent.length) return <div className="panel-body">
    <DashedEmpty icon={HistoryIcon} title={admin ? '当前没有观影记录' : '当前没有观影历史'}
      description={admin ? '当用户通过映渡播放影片后，记录会显示在这里。' : '通过映渡播放影片后，观看记录会显示在这里。'} />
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
  const watch = useCachedPortalResource(load, '/watch', 30_000);
  const requests = useResource(load, '/requests?page=1&version=' + requestVersion);
  const library = useCachedPortalResource(load, '/library', 60_000);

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
    <section className="portal-hero">
      <div className="portal-hero-copy">
        <div className="pill-row">
          <Badge tone="success">主站正常</Badge>
          <Badge tone={library.error ? 'warning' : library.data ? 'success' : 'neutral'}>
            {profile.server || '媒体库'}{library.error ? ' 暂不可用' : library.data ? ' 在线' : ''}
          </Badge>
          {profile.provider === 'guangya'
            ? <Badge tone={account ? 'info' : 'warning'}>{account ? '光鸭已绑定' : '待绑定光鸭'}</Badge>
            : <Badge tone={account ? 'info' : 'warning'}>{account ? '115 已绑定' : '待绑定 115'}</Badge>}
        </div>
        <h1>你好，{profile.username}</h1>
      </div>
      <div className="actions portal-hero-actions">
        <Button variant="primary" icon={Sparkles} onClick={() => onNavigate('discover')}>发现挑片</Button>
        <Button icon={ListVideo} onClick={() => onNavigate('requests')}>求片工作台</Button>
      </div>
    </section>

    <div className="metric-row metric-row--4">
      <Metric label="电影收录" value={library.data?.movie_count?.toLocaleString('zh-CN') ?? '—'} sub={profile.server || '媒体库'} icon={Film} tone="sky" />
      <Metric label="剧集收录" value={library.data?.series_count?.toLocaleString('zh-CN') ?? '—'} sub="在库可播剧集" icon={Tv} tone="emerald" />
      <Metric label="累计观看" value={watchData ? duration(watchData.watched) : '—'} sub={watchData ? '近 7 天 ' + duration(weekTotal) : '暂无统计'} icon={Clock3} tone="amber" />
      <Metric label="我的求片" value={requests.data ? requests.data.total : '—'} sub={requests.data ? `跟进 ${pendingCount} · 完成 ${fulfilledCount}` : '—'} icon={ListVideo} tone="violet" />
    </div>

    <LibraryShelf resource={library} onSelect={onSelect} />

    <section className="home-footer-strip" aria-label="账号与快捷入口">
      <div className="home-meta-group">
        <div>
          <span className="muted"><Cloud size={13} aria-hidden="true" /> {profile.provider === 'guangya' ? '光鸭播放目录' : '115 播放目录'}</span>
          <strong title={account?.folder}>{account?.folder || '未配置'}</strong>
        </div>
        <div>
          <span className="muted"><Play size={13} aria-hidden="true" /> 上次播放</span>
          <strong className="tabular">{lastPlay}</strong>
        </div>
      </div>
      <div className="actions">
        <Button variant="ghost" icon={Server} onClick={() => onNavigate('lines')}>播放线路</Button>
        <Button variant="ghost" icon={CalendarDays} onClick={() => onNavigate('calendar')}>追剧日历</Button>
        <Button variant="ghost" icon={User} onClick={() => onNavigate('account')}>
          {profile.provider === 'guangya' ? '账户与光鸭' : '账户与 115'}
        </Button>
      </div>
    </section>
  </>;
}

const catalogTabs = { trending: '全部热门', movie: '电影', tv: '电视剧' };

function Discover({ load, query, onQuery, submitted, onSelect }) {
  const [text, setText] = useState(query.q);
  const resource = useCachedPortalResource(load, '/catalog?' + new URLSearchParams(query), 120_000);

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
    <section className="discover-hero">
      <div className="discover-hero-head">
        <div>
          <p className="page-eyebrow">DISCOVER</p>
          <h1>发现</h1>
        </div>
        <div className="segments" role="group" aria-label="筛选媒体分类">
          {Object.entries(catalogTabs).map(([key, label]) => (
            <button type="button" key={key} aria-pressed={(query.tab === 'search' ? '' : query.tab) === key}
              onClick={() => browse(key)}>{label}</button>
          ))}
        </div>
      </div>
      <form className="discover-search" onSubmit={(event) => { event.preventDefault(); if (text.trim()) browse('search', text.trim()); }}>
        <label className="search-field"><Search size={18} aria-hidden="true" />
          <input type="search" value={text} onChange={(event) => setText(event.target.value)} maxLength={120}
            aria-label="搜索片名" placeholder="搜索电影、剧集标题…" />
        </label>
        <Button type="submit" variant="primary" icon={Search}>搜索</Button>
      </form>
    </section>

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

function PlaybackHistory({ load }) {
  const resource = useCachedPortalResource(load, '/watch', 30_000);
  const [kind, setKind] = useState('all');
  const [days, setDays] = useState('30');
  const analytics = useCachedPortalResource(load, '/watch/analytics?days=' + days, 30_000);

  function refresh() {
    resource.refresh();
    analytics.refresh();
  }

  const periodStats = analytics.data?.days ? summarizeWatchDays(analytics.data.days) : null;

  return <>
    <PageHeading eyebrow="PLAYBACK HISTORY" title="观影历史" description="按北京时间的开播日统计你的观影趋势与历史记录。"
      actions={<>
        <WatchPeriod value={days} onChange={setDays} />
        <Button variant="primary" icon={RefreshCw} onClick={refresh} disabled={resource.loading || analytics.loading}>刷新</Button>
      </>} />
    <ResourceState resource={resource} loading="正在读取观影历史…">{(data) => {
      const recent = data.recent ?? [];
      const movies = recent.filter((item) => !item.series);
      const episodes = recent.filter((item) => Boolean(item.series));
      const filtered = kind === 'movie' ? movies : kind === 'tv' ? episodes : recent;
      const last = recent[0]?.started_at ? shortDate.format(new Date(recent[0].started_at)) : '—';
      return <div className="watch-page-sections">
        <div className="metric-row metric-row--4">
          <Metric label={`近 ${days} 天观看时长`}
            value={periodStats ? duration(periodStats.totalSeconds) : '—'}
            sub={`累计观看 ${duration(data.watched)}`} icon={Clock3} tone="sky" />
          <Metric label={`近 ${days} 天播放次数`}
            value={periodStats ? periodStats.totalSessions + ' 次' : '—'}
            sub={`电影 ${movies.length} · 剧集 ${episodes.length}`} icon={Clapperboard} tone="emerald" />
          <Metric label="活跃天数"
            value={periodStats ? `${periodStats.activeDays} / ${periodStats.dayCount} 天` : '—'}
            sub={periodStats?.peakSeconds ? `单日峰值 ${duration(periodStats.peakSeconds)}` : '暂无峰值记录'} icon={CalendarDays} tone="violet" />
          <Metric label="最近播放" value={last}
            sub={periodStats?.totalSessions ? `单次均长 ${duration(periodStats.avgSessionSeconds)}` : `历史 ${recent.length} 条`} icon={HistoryIcon} tone="amber" />
        </div>
        <WatchCharts resource={analytics} />
        <Panel title="最近播放记录" actions={<div className="segments" role="group" aria-label="筛选媒体类型">
          {[['all', '全部'], ['movie', '电影'], ['tv', '剧集']].map(([value, label]) => (
            <button type="button" key={value} aria-pressed={kind === value} onClick={() => setKind(value)}>{label}</button>
          ))}
        </div>}>
          <WatchTable recent={filtered} />
        </Panel>
      </div>;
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

  const hasApproved = tickets.data?.items.some((item) => item.status === 'approved');
  useEffect(() => {
    if (!hasApproved) return;
    const timer = setInterval(() => {
      if (document.visibilityState === 'visible') tickets.refresh();
    }, 10000);
    return () => clearInterval(timer);
  }, [hasApproved, tickets.refresh]);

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
    <PageHeading eyebrow="REQUESTS" title="求片" description="搜索 TMDB 电影或剧集发起求片，或为他人进行中的求片点「同求」。"
      actions={<>
        <div className="stat-strip tabular" aria-label="求片概览">
          <span>全部 <b>{tickets.data ? tickets.data.total : '—'}</b></span>
          <span>待审批 <b>{tickets.data ? pendingCount : '—'}</b></span>
          <span>已通过 <b>{tickets.data ? approvedCount : '—'}</b></span>
          <span>已完成 <b>{tickets.data ? fulfilledCount : '—'}</b></span>
        </div>
        <Button variant="ghost" icon={RefreshCw} onClick={tickets.refresh} disabled={tickets.loading}>刷新进度</Button>
      </>} />
    <form className="filter-bar request-search-bar" onSubmit={doSearch}>
      <label className="search-field"><Search size={17} aria-hidden="true" />
        <input type="search" value={text} onChange={(event) => setText(event.target.value)} maxLength={120}
          aria-label="搜索电影或剧集" placeholder="输入片名搜索 TMDB 发起求片，例如：沙丘 / Dark / The Batman" />
      </label>
      <SelectMenu aria-label="筛选类型" value={kindFilter} onChange={setKindFilter}
        options={[['all', '全部类型'], ['movie', '电影'], ['tv', '电视剧']]} />
      <Button type="submit" variant="primary" icon={Search} disabled={searchRes.loading}>搜索影片</Button>
      {searchTerm && <Button variant="ghost" onClick={() => { setSearchTerm(''); setSelected(null); setText(''); }}>收起结果</Button>}
    </form>

    {feedback && <div className="workspace-feedback"><Feedback tone={feedback.tone}>{feedback.message}</Feedback></div>}

    {searchTerm && <Panel title={`“${searchTerm}”的 TMDB 搜索结果`} className="request-search-panel"
      actions={<Button variant="ghost" onClick={() => { setSearchTerm(''); setSelected(null); }}>关闭</Button>}>
      <div className="panel-body">
        <div className="workspace-split workspace-split--inline">
          <div>
            <ResourceState resource={searchRes} loading="正在搜索 TMDB 片库…">{() => results.length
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
              : <DashedEmpty icon={Film} title="没有找到匹配结果" description="请尝试其他关键词或切换类型筛选。" />}</ResourceState>
          </div>
          <div className="selected-pane">
            {!selected ? <DashedEmpty icon={Send} title="选择左侧影片" description="点击任意搜索结果预览信息并发起求片。" />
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
        </div>
      </div>
    </Panel>}

    <div className="settings-stack">
      <RequestDownloads items={ticketItems} />
      <div className="split-grid">
        <RequestBoard load={load} version={version} onJoin={onRequest} />
        <Panel title="我的求片记录">
          <ResourceState resource={tickets} loading="正在读取求片记录…">{(data) => data.items.length
            ? <ul className="request-list">{data.items.map((item) => <li key={item.id}>
              <span className="request-poster"><Poster src={item.poster} /></span>
              <div><strong>{item.title}</strong><div className="muted">
                {item.joined ? '同求 · ' : ''}{item.support_count ?? 0} 人支持 · {new Date(item.created_at).toLocaleString()}</div>
                {item.note && <p>{item.note}</p>}<AutomationStatus item={item} /></div>
              <RequestBadge status={item.status} />
            </li>)}</ul>
            : <div className="panel-body"><DashedEmpty icon={ListVideo} title="还没有求片记录" description="在上方搜索想看的电影或剧集即可发起求片。" /></div>}</ResourceState>
        </Panel>
      </div>
    </div>
    {tickets.data && <Pagination page={tickets.data.page} pages={requestPages(tickets.data.total)} disabled={tickets.loading} onChange={onPage} />}
  </>;
}
