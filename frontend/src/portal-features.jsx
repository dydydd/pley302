import { useEffect, useState } from 'react';
import { ArrowUpRight, Bell, Check, Copy, Film, Heart, Plus, RefreshCw, Server, ThumbsUp, X } from 'lucide-react';
import {
  Badge, Button, DashedEmpty, Feedback, Modal, PageHeading, Pagination, Panel,
  RequestBadge, ResourceState, useResource, useToast,
} from './shared.jsx';
import { useCachedPortalResource } from './portal-cache.jsx';

const number = new Intl.NumberFormat('zh-CN');
const timestamp = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium', timeStyle: 'short' });
const pages = (total) => Math.max(1, Math.ceil(total / 30));
export const mediaKey = (item) => item.key ?? item.kind + ':' + item.id;
const kindLabel = (item) => item.kind === 'movie' ? '电影' : item.episode ? '单集' : '电视剧';

function mediaInput(item) {
  return {
    ...(item.library_id ? { library_id: item.library_id } : {}),
    ...(item.id ? { kind: item.kind, tmdb_id: item.id } : {}),
  };
}

export function Poster({ src, fallback }) {
  const [failed, setFailed] = useState([]);
  const image = [src, fallback].find((candidate) => candidate && !failed.includes(candidate));
  return image ? <img src={image} alt="" loading="lazy" referrerPolicy="no-referrer" onError={() => setFailed((previous) => [...previous, image])} />
    : <span className="poster-fallback"><Film size={24} aria-hidden="true" /><span>暂无海报</span></span>;
}

function MediaCard({ item, onSelect, library }) {
  return <button type="button" className="discover-card" onClick={() => onSelect(item)}>
    <div className="discover-poster">
      <Poster key={item.poster} src={item.poster} />
      <span className={`discover-badge ${library ? 'discover-badge--done' : ''}`}>{kindLabel(item)}</span>
    </div>
    <span className="discover-title" title={item.title}>{item.title}</span>
    <span className="discover-year">{[item.year, item.rating != null && 'TMDB ' + item.rating.toFixed(1)].filter(Boolean).join(' · ')}</span>
  </button>;
}

export function MediaCards({ items, onSelect, library = false }) {
  return <div className="discover-grid">{items.map((item) => <MediaCard key={item.library_id ?? mediaKey(item)}
    item={item} onSelect={onSelect} library={library} />)}</div>;
}

export function LibraryShelf({ resource, onSelect }) {
  const [kind, setKind] = useState('movies');
  return <>
    <div className="section-head">
      <h2>最近入库</h2>
      <div className="actions">
        <div className="segments" role="group" aria-label="入库类型">
          <button type="button" aria-pressed={kind === 'movies'} onClick={() => setKind('movies')}>电影</button>
          <button type="button" aria-pressed={kind === 'series'} onClick={() => setKind('series')}>剧集</button>
        </div>
        <Button variant="ghost" icon={RefreshCw} onClick={resource.refresh} disabled={resource.loading}>刷新</Button>
      </div>
    </div>
    <ResourceState resource={resource} loading="正在读取媒体库…">{(data) => data[kind].length
      ? <MediaCards items={data[kind]} onSelect={onSelect} library />
      : <DashedEmpty icon={Film} title={kind === 'movies' ? '暂无入库电影' : '暂无入库剧集'} />}</ResourceState>
  </>;
}

export function MediaDetail({ item, load, submitted, onClose, onFavorite, onRequest }) {
  const toast = useToast();
  const detail = useResource(load, '/media?' + new URLSearchParams(mediaInput(item)));
  const [favorite, setFavorite] = useState(null);
  const [busy, setBusy] = useState('');
  const [feedback, setFeedback] = useState(null);
  const entry = detail.data?.item;
  const saved = favorite ?? detail.data?.favorite;
  const requested = entry?.id && submitted.has(entry.kind + ':' + entry.id);

  async function toggleFavorite() {
    setBusy('favorite');
    setFeedback(null);
    try {
      if (saved) await load('/favorites/' + encodeURIComponent(entry.key), { method: 'DELETE' });
      else await load('/favorites', { method: 'POST', body: mediaInput(entry) });
      setFavorite(!saved);
      onFavorite();
      toast(saved ? '已取消收藏' : '已加入收藏', 'success');
    } catch (error) {
      setFeedback({ text: error.message, tone: 'error' });
    } finally {
      setBusy('');
    }
  }

  async function request() {
    setBusy('request');
    setFeedback(null);
    try {
      const result = await load('/requests', { method: 'POST', body: { kind: entry.kind, tmdb_id: entry.id } });
      onRequest(entry);
      toast(result.joined ? '已加入现有求片' : '求片已提交', 'success');
    } catch (error) {
      setFeedback({ text: error.message, tone: 'error' });
    } finally {
      setBusy('');
    }
  }

  return <Modal title={item.title} onClose={onClose} busy={!!busy}>
    <div className="modal-body form-stack">
      <ResourceState resource={detail} loading="正在读取影片详情…">{({ item: media }) => <>
        <div className="media-detail">
          <div className="media-detail-poster"><Poster key={media.poster} src={media.poster} /></div>
          <div className="media-detail-meta">
            <div className="pill-row">
              <Badge>{kindLabel(media)}</Badge>
              <Badge tone={media.in_library === true ? 'success' : media.in_library === false ? 'neutral' : 'warning'}>
                {media.in_library === true ? '库内已有' : media.in_library === false ? '库内未收录' : '暂无法确认'}
              </Badge>
            </div>
            <dl className="media-detail-facts">
              <div><dt>TMDB 评分</dt><dd>{media.rating == null ? '暂无评分' : media.rating.toFixed(1) + ' / 10'}</dd></div>
              <div><dt>{media.kind === 'movie' ? '上映日期' : media.episode ? '播出日期' : '首播日期'}</dt><dd>{media.date || '暂无日期'}</dd></div>
            </dl>
            {media.genres.length > 0 && <div className="genre-chips" aria-label="类型标签">
              {media.genres.map((genre) => <span className="genre-chip" key={genre}>{genre}</span>)}
            </div>}
          </div>
        </div>
        <section className="media-overview"><h3>剧情简介</h3><p>{media.overview || '暂无简介。'}</p></section>
      </>}</ResourceState>
      <Feedback tone={feedback?.tone}>{feedback?.text}</Feedback>
    </div>
    <footer>
      {entry && <>
        <Button variant={saved ? 'default' : 'primary'} icon={Heart} aria-pressed={!!saved} onClick={toggleFavorite} disabled={!!busy}>
          {busy === 'favorite' ? '保存中…' : saved ? '取消收藏' : '收藏'}
        </Button>
        <Button icon={requested ? Check : Plus} onClick={request} disabled={!!busy || !entry.id || !!requested || entry.in_library === true}>
          {busy === 'request' ? '提交中…' : requested ? '已提交或同求' : entry.in_library === true ? '库内已有' : '求片'}
        </Button>
      </>}
    </footer>
  </Modal>;
}

export function Favorites({ load, version, onSelect, onChange }) {
  const [kind, setKind] = useState('');
  const [page, setPage] = useState(1);
  const [busy, setBusy] = useState(null);
  const [error, setError] = useState('');
  const resource = useResource(load, '/favorites?' + new URLSearchParams({ kind, page, version }));
  const stats = resource.data?.stats;

  useEffect(() => {
    if (resource.data && page > pages(resource.data.total)) setPage(pages(resource.data.total));
  }, [resource.data, page]);

  async function remove(item) {
    setBusy(item.key);
    setError('');
    try {
      await load('/favorites/' + encodeURIComponent(item.key), { method: 'DELETE' });
      onChange();
    } catch (error) {
      setError(error.message);
    } finally {
      setBusy(null);
    }
  }

  const tabs = [
    ['', '全部', stats?.total],
    ['movie', '电影', stats?.movie],
    ['tv', '剧集', stats?.tv],
  ];

  return <>
    <PageHeading eyebrow="FAVORITES" title="我的收藏"
      actions={<div className="segments" role="group" aria-label="筛选收藏类型">
        {tabs.map(([value, label, count]) => (
          <button type="button" key={value || 'all'} aria-pressed={kind === value}
            onClick={() => { setKind(value); setPage(1); }}>
            {label}{count != null && <span className="segment-count">{count}</span>}
          </button>
        ))}
      </div>} />
    <Feedback>{error}</Feedback>
    <ResourceState resource={resource} loading="正在读取收藏…">{(data) => <>
      {data.items.length ? <div className="discover-grid">{data.items.map((item) => <article className="favorite-card" key={item.key}>
        <MediaCard item={item} onSelect={onSelect} />
        <button type="button" className="favorite-remove" aria-label={'取消收藏 ' + item.title} title="取消收藏"
          disabled={!!busy} onClick={() => remove(item)}>
          <X size={14} aria-hidden="true" />
        </button>
      </article>)}</div> : <DashedEmpty icon={Heart} title="暂无收藏" description="在首页或发现页点击影片详情，即可将想看的作品加入收藏。" />}
      <Pagination page={data.page} pages={pages(data.total)} onChange={setPage} disabled={resource.loading} />
    </>}</ResourceState>
  </>;
}

const players = [
  { name: 'Infuse', text: '打开「添加文件」，选择 Emby 或 Jellyfin，手动填写线路地址和媒体账号。',
    href: 'https://support.firecore.com/hc/en-us/articles/360006462093-Streaming-from-Plex-Emby-and-Jellyfin' },
  { name: 'VidHub', text: '在「影视服务器」选择对应服务器类型，粘贴线路地址并登录。',
    href: 'https://zh.vidhub.okaapps.com/file-sources/' },
  { name: 'SenPlayer', text: '在媒体服务器中添加 Emby 或 Jellyfin，填入线路地址、用户名和密码。',
    href: 'https://apps.apple.com/cn/app/senplayer-media-player/id6443975850' },
];

function lineAddress(line) {
  if (line.public_address) return line.public_address;
  const url = new URL(window.location.origin);
  url.protocol = 'http:';
  url.port = line.port;
  return url.origin + (line.base_path ?? '');
}

async function copyAddress(address) {
  if (navigator.clipboard && window.isSecureContext) {
    await navigator.clipboard.writeText(address);
    return;
  }
  const field = document.createElement('textarea');
  field.value = address;
  field.style.position = 'fixed';
  field.style.opacity = '0';
  const previous = document.activeElement;
  document.body.append(field);
  field.select();
  try {
    if (!document.execCommand('copy')) throw new Error('复制失败，请手动选择地址复制。');
  } finally {
    field.remove();
    previous?.focus();
  }
}

export function PlaybackLines({ load }) {
  const toast = useToast();
  const resource = useCachedPortalResource(load, '/lines', 30_000);
  const [copied, setCopied] = useState(null);
  const items = resource.data?.items ?? [];
  const onlineCount = items.filter((line) => line.online).length;
  const offlineCount = items.length - onlineCount;

  async function copy(line) {
    setCopied(null);
    try {
      await copyAddress(lineAddress(line));
      setCopied(line.port);
      toast(`已复制「${line.name}」接入地址`, 'success');
    } catch {
      toast('复制失败，请手动选择地址复制', 'error');
    }
  }

  return <>
    <PageHeading eyebrow="PLAYBACK" title="播放线路" description="复制下方接入地址到你的 Emby / Jellyfin 客户端即可直连播放。"
      actions={<>
        {resource.data && <Badge tone={offlineCount === 0 && items.length ? 'success' : 'warning'}>
          {onlineCount} / {items.length} 条在线
        </Badge>}
        <Button variant="primary" icon={RefreshCw} onClick={resource.refresh} disabled={resource.loading}>刷新状态</Button>
      </>} />
    <ResourceState resource={resource} loading="正在检查线路…">{({ items }) => items.length
      ? <div className="line-list">{items.map((line) => {
        const address = lineAddress(line);
        return <article className="line-card" key={line.port}>
          <div className="line-card-head">
            <span className={`status-dot ${line.online ? 'status-dot--ok' : 'status-dot--warn'}`} aria-hidden="true" />
            <div>
              <h2>{line.name}</h2>
              <small className="muted">{line.kind === 'jellyfin' ? 'Jellyfin' : 'Emby'}</small>
              <small className="muted">{line.public_address ? '公网接入地址' : '代理端口接入地址'}</small>
            </div>
            <Badge tone={line.online ? 'success' : 'warning'}>{line.online ? '在线' : '暂不可达'}</Badge>
          </div>
          <div className="line-card-controls">
            <input className="connection-address" value={address} readOnly aria-label={line.name + '接入地址'} onFocus={(event) => event.target.select()} />
            <div className="actions">
              <Button variant="primary" icon={copied === line.port ? Check : Copy} onClick={() => copy(line)}>
                {copied === line.port ? '已复制' : '复制地址'}
              </Button>
              <a className="button" href={address} target="_blank" rel="noopener noreferrer"><ArrowUpRight size={15} aria-hidden="true" />打开</a>
            </div>
          </div>
        </article>;
      })}</div> : <DashedEmpty icon={Server} title="暂无已启用的播放线路" />}</ResourceState>

    <div className="section-head"><h2>推荐客户端接入</h2></div>
    <div className="player-guide-grid">
      {players.map((player) => <article className="player-guide-card" key={player.name}>
        <h3>{player.name}</h3>
        <p>{player.text}</p>
        <a className="resource-link" href={player.href} target="_blank" rel="noopener noreferrer">官方配置说明 <ArrowUpRight size={14} aria-hidden="true" /></a>
      </article>)}
    </div>
  </>;
}

export function Notifications({ load, onRequests }) {
  const toast = useToast();
  const [open, setOpen] = useState(false);
  const [page, setPage] = useState(1);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const resource = useResource(load, '/notices?page=' + page);
  const { refresh } = resource;
  const count = resource.data?.unread ?? 0;

  useEffect(() => {
    const timer = window.setInterval(() => { if (document.visibilityState === 'visible') refresh(); }, 30_000);
    window.addEventListener('focus', refresh);
    return () => { clearInterval(timer); window.removeEventListener('focus', refresh); };
  }, [refresh]);

  async function mark(id) {
    setBusy(true);
    setError('');
    try {
      await load('/notices/read', { method: 'POST', body: id ? { id } : {} });
      refresh();
      toast(id ? '已标为已读' : '已全部标为已读', 'success');
    } catch (error) {
      setError(error.message);
    } finally {
      setBusy(false);
    }
  }

  return <>
    <Button className="icon-button notification-trigger" variant="ghost" icon={Bell}
      aria-label={count ? `消息中心，${number.format(count)} 条未读` : '消息中心'} aria-haspopup="dialog"
      onClick={() => { setOpen(true); setError(''); refresh(); }}>
      {count > 0 && <span className="notification-count" aria-hidden="true">{count > 99 ? '99+' : count}</span>}
    </Button>
    {open && <Modal title="消息中心" onClose={() => setOpen(false)} busy={busy} className="notification-dialog">
      <div className="modal-body form-stack">
        <div className="section-head notice-toolbar">
          <span className="muted">{count ? `${number.format(count)} 条未读` : '暂无未读消息'}</span>
          <Button icon={Check} disabled={busy || count === 0} onClick={() => mark()}>全部标为已读</Button>
        </div>
        <Feedback>{error}</Feedback>
        <ResourceState resource={resource} loading="正在读取消息…">{(data) => <>
          {data.items.length ? <ul className="notice-list">{data.items.map((notice) => <li key={notice.id} className={notice.unread ? 'notice-unread' : ''}>
            <div className="notice-heading">
              <div className="notice-title">
                {notice.unread && <span className="notice-dot" aria-hidden="true" />}
                <strong>{notice.title}</strong>
              </div>
              <Badge tone={notice.request_id ? 'info' : 'neutral'}>{notice.request_id ? '求片' : '公告'}</Badge>
            </div>
            <time className="muted" dateTime={new Date(notice.created_at).toISOString()}>{timestamp.format(notice.created_at)}</time>
            <p>{notice.body}</p>
            <div className="actions">
              {notice.request_id && <Button variant="ghost" onClick={() => { setOpen(false); onRequests(); }}>查看求片</Button>}
              {notice.unread && <Button variant="ghost" onClick={() => mark(notice.id)} disabled={busy}>标为已读</Button>}
            </div>
          </li>)}</ul> : <DashedEmpty icon={Bell} title="暂无消息" />}
          <Pagination page={data.page} pages={pages(data.total)} onChange={setPage} disabled={busy || resource.loading} />
        </>}</ResourceState>
      </div>
    </Modal>}
  </>;
}

export function RequestBoard({ load, version, onJoin }) {
  const toast = useToast();
  const [page, setPage] = useState(1);
  const [busy, setBusy] = useState(null);
  const resource = useResource(load, '/requests/active?' + new URLSearchParams({ page, version }));

  useEffect(() => {
    if (resource.data && page > pages(resource.data.total)) setPage(pages(resource.data.total));
  }, [resource.data, page]);

  async function support(item) {
    setBusy(item.id);
    try {
      await load('/requests/' + item.id + '/support', { method: 'POST' });
      onJoin({ kind: item.kind, id: item.tmdb_id });
      toast(`已加入「${item.title}」的同求`, 'success');
    } catch (error) {
      toast(error.message, 'error');
      if (error.status === 409) resource.refresh();
    } finally {
      setBusy(null);
    }
  }

  return <Panel title="全站进行中的求片">
    <div className="panel-body">
      <ResourceState resource={resource} loading="正在读取全站求片…">{(data) => <>
        {data.items.length ? <ul className="request-list community-request-list">{data.items.map((item) => <li key={item.id}>
          <span className="request-poster"><Poster src={item.poster} /></span>
          <div className="request-title">
            <strong>{item.title}</strong>
            <div className="muted">{kindLabel(item)} · {number.format(item.support_count)} 人支持</div>
          </div>
          <RequestBadge status={item.status} />
          <Button icon={item.joined ? Check : ThumbsUp} aria-label={(item.joined ? '已同求 ' : '同求 ') + item.title}
            onClick={() => support(item)} disabled={!!busy || item.own || item.joined}>
            {item.own ? '我提交的' : item.joined ? '已同求' : busy === item.id ? '提交中…' : '同求'}
          </Button>
        </li>)}</ul> : <DashedEmpty icon={Film} title="暂无进行中的求片" />}
        <Pagination page={data.page} pages={pages(data.total)} onChange={setPage} disabled={resource.loading} />
      </>}</ResourceState>
    </div>
  </Panel>;
}
