import { Activity, Film, MapPin, Pause, Play, RefreshCw, Tv } from 'lucide-react';
import { Badge, Button, Empty, Panel, ResourceState } from './shared.jsx';
import { MediaProgressCard } from './media-progress-card.jsx';

const playMethods = { DirectPlay: '直接播放', DirectStream: '转封装', Transcode: '转码' };

function timestamp(seconds) {
  if (seconds == null) return '—';
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor(seconds / 60) % 60;
  return [hours || null, String(minutes).padStart(2, '0'), String(seconds % 60).padStart(2, '0')]
    .filter((part) => part != null).join(':');
}

function PlaybackCard({ item, path }) {
  const title = item.series || item.title || '未知媒体';
  const client = [item.client, item.device !== item.client && item.device].filter(Boolean).join(' · ');
  const summary = [item.username || item.user_id, client, item.series && item.title].filter(Boolean).join(' · ');
  const percent = item.duration_seconds > 0 && item.position_seconds != null
    ? Math.min(100, 100 * item.position_seconds / item.duration_seconds) : null;
  const Status = item.paused ? Pause : Play;
  return <MediaProgressCard title={title} titleMeta={item.episode} summary={summary}
    image={item.poster_id ? path + '/playback/poster/' + encodeURIComponent(item.poster_id) : null}
    icon={item.kind === 'Episode' ? Tv : Film} state={item.paused ? 'paused' : 'playing'}
    percent={percent} progressLabel={title + ' 播放进度'}
    metrics={<span>{timestamp(item.position_seconds)} / {timestamp(item.duration_seconds)}</span>}
    footer={<>
      <span><Status size={14} aria-hidden="true" />{item.paused ? '已暂停' : '播放中'}</span>
      {playMethods[item.method] && <span>{playMethods[item.method]}</span>}
    </>}>
    <div className="live-playback-network">
      <span><b>IP</b> {item.ip ?? '未知'}</span>
      <span><MapPin size={14} aria-hidden="true" />{item.region ?? '地区未知'}</span>
    </div>
  </MediaProgressCard>;
}

export function LivePlayback({ resource, path, onSettings }) {
  return <Panel title="实时播放" actions={<Button icon={RefreshCw} onClick={resource.refresh}
    disabled={resource.loading}>刷新</Button>}>
    <ResourceState resource={resource} loading="正在检查播放会话…">{(data) => {
      const sessions = [...data.items, ...(data.paused_items ?? [])];
      return <>
        <div className="panel-body live-playback-heading">
          <div className="actions">
            <span className={`status-dot ${data.fallback ? 'status-dot--warn' : 'status-dot--ok'}`} aria-hidden="true" />
            <Badge tone={data.fallback ? 'warning' : 'info'}>{data.source === 'upstream' ? '上游会话' : '代理近 2 分钟上报'}</Badge>
            <small className="muted">{data.fallback ? '上游会话暂不可用，显示代理上报。' : '每 15 秒自动刷新 · 并发仅统计播放中会话'}</small>
          </div>
          <div className="actions">
            {data.geoip_db_ip && <a className="live-playback-attribution" href="https://db-ip.com" target="_blank" rel="noreferrer">IP Geolocation by DB-IP</a>}
            {!data.geoip_configured && <Button variant="ghost" onClick={onSettings}>配置地区数据库</Button>}
          </div>
        </div>
        {sessions.length
          ? <div className="panel-body media-progress-grid">{sessions.map((item) => <PlaybackCard key={item.id} item={item} path={path} />)}</div>
          : <Empty icon={Activity}>当前没有播放会话。</Empty>}
      </>;
    }}</ResourceState>
  </Panel>;
}
