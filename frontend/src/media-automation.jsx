import { useState } from 'react';
import { ArrowDown, ArrowUp, CalendarDays, ChevronLeft, ChevronRight, Download, Film, Pause, RefreshCw, Tv } from 'lucide-react';
import { MediaProgressCard } from './media-progress-card.jsx';
import { useCachedPortalResource } from './portal-cache.jsx';
import { Poster } from './portal-features.jsx';
import {
  Badge, Button, DashedEmpty, Empty, PageHeading, Panel, ResourceState,
} from './shared.jsx';

const dayMs = 86400000;
const weekday = ['周一', '周二', '周三', '周四', '周五', '周六', '周日'];

const automationStates = {
  waiting: ['warning', '等待处理'],
  queued: ['info', '已排队'],
  submitted: ['info', 'MoviePilot 已接单'],
  error: ['error', '处理失败'],
  fulfilled: ['success', '已核实入库'],
};

export function AutomationStatus({ item }) {
  const state = automationStates[item.automation_status];
  if (!state) return null;
  return <div className="media-automation-status">
    <Badge tone={state[0]}>{state[1]}</Badge>
    {item.automation_note && <span className="muted">{item.automation_note}</span>}
  </div>;
}

function displayBytes(bytes) {
  if (!bytes) return '—';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  const unit = Math.min(units.length - 1, Math.floor(Math.log(Math.max(1, bytes)) / Math.log(1024)));
  return (bytes / (1024 ** unit)).toLocaleString('zh-CN', { maximumFractionDigits: 2 }) + ' ' + units[unit];
}

function rate(value) {
  if (!value) return '—';
  return value.endsWith('/s') ? value : value + '/s';
}

const downloadStates = {
  downloading: '下载中',
  paused: '已暂停',
  downloaded: '等待 Emby 入库',
};

function DownloadCard({ item, download }) {
  const Status = download.state === 'paused' ? Pause : Download;
  return <MediaProgressCard image={item.poster} title={item.title} titleMeta={download.episode}
    icon={item.kind === 'tv' ? Tv : Film} state={download.state} percent={download.percent}
    progressLabel={item.title + ' 下载进度'}
    summary={(item.kind === 'tv' ? '电视剧' : '电影') + ' · ' + displayBytes(download.size_bytes) + ' · MoviePilot'}
    metrics={<>
      <span aria-label={'下载速度 ' + rate(download.download_speed)}><ArrowDown size={14} aria-hidden="true" />{rate(download.download_speed)}</span>
      <span aria-label={'上传速度 ' + rate(download.upload_speed)}><ArrowUp size={14} aria-hidden="true" />{rate(download.upload_speed)}</span>
    </>}
    footer={<>
      <span><Status size={14} aria-hidden="true" />{downloadStates[download.state]}</span>
      {download.state === 'downloading' && download.remaining && download.remaining !== '--' &&
        <span>剩余 {download.remaining}</span>}
    </>} />;
}

export function RequestDownloads({ items }) {
  const cards = items.flatMap((item) => (item.downloads ?? []).map((download, index) =>
    <DownloadCard key={item.id + ':' + index} item={item} download={download} />));
  if (!cards.length) return null;
  return <Panel title="下载进度"><div className="panel-body media-progress-grid">{cards}</div></Panel>;
}

function episodeCode(item) {
  return 'S' + String(item.season).padStart(2, '0') + 'E' + String(item.episode).padStart(2, '0');
}

function monday(offset) {
  const date = new Date(Date.now() + 8 * 3600000);
  const daysFromMonday = (date.getUTCDay() + 6) % 7;
  date.setUTCDate(date.getUTCDate() - daysFromMonday + offset * 7);
  return date.toISOString().slice(0, 10);
}

function dateAt(start, day) {
  return new Date(Date.parse(start) + day * dayMs).toISOString().slice(0, 10);
}

function shortDate(day) {
  return Number(day.slice(5, 7)) + ' 月 ' + Number(day.slice(8)) + ' 日';
}

function CalendarEpisode({ item, today, onSelect }) {
  let [tone, label] = ['neutral', '待播出'];
  if (item.available) [tone, label] = ['success', '已入库'];
  else if (item.air_date < today) [tone, label] = ['warning', '未入库'];
  else if (item.air_date === today) [tone, label] = ['info', '今日播出'];
  return <li>
    <button type="button" className="calendar-episode"
      onClick={() => onSelect({ kind: 'tv', id: item.tmdb_id, library_id: item.series_id, title: item.series_title })}>
      <span className="calendar-episode-poster"><Poster src={item.poster} fallback={item.fallback_poster} /></span>
      <span className="calendar-episode-details">
        <strong title={item.series_title}>{item.series_title}</strong>
        <small className="muted tabular">{episodeCode(item)}{item.episode_title && ' · ' + item.episode_title}</small>
        <Badge tone={tone}>{label}</Badge>
      </span>
    </button>
  </li>;
}

export function Calendar({ load, favoriteVersion, onSelect }) {
  const [offset, setOffset] = useState(0);
  const start = monday(offset);
  const resource = useCachedPortalResource(load, '/calendar?' + new URLSearchParams({ start, version: favoriteVersion }), 30_000);

  return <>
    <PageHeading eyebrow="CALENDAR" title="追剧日历" description={`${shortDate(start)} — ${shortDate(dateAt(start, 6))} · 收藏剧集播出与入库安排`}
      actions={<>
        <nav className="calendar-nav" aria-label="切换播出周">
          <Button icon={ChevronLeft} className="icon-button" aria-label="上一周" onClick={() => setOffset((week) => week - 1)} />
          <Button onClick={() => setOffset(0)} disabled={offset === 0}>本周</Button>
          <Button icon={ChevronRight} className="icon-button" aria-label="下一周" onClick={() => setOffset((week) => week + 1)} />
        </nav>
        <Button variant="ghost" icon={RefreshCw} onClick={resource.refresh} disabled={resource.loading}>刷新</Button>
      </>} />
    <ResourceState resource={resource} loading="正在读取播出安排…">{({ items, today, configured }) => {
      if (!items.length) return <Panel title="本周播出安排"><div className="panel-body">
        {configured
          ? <DashedEmpty icon={CalendarDays} title="这周暂无收藏剧集更新" description="把想追的剧加入「我的收藏」，有更新安排时就会显示在这里。" />
          : <Empty icon={CalendarDays}>媒体服务器尚未启用日历同步。</Empty>}
      </div></Panel>;
      return <div className="calendar-week">{weekday.map((name, index) => {
        const date = dateAt(start, index);
        const episodes = items.filter((item) => item.air_date === date);
        return <section key={date} className="calendar-day" aria-label={shortDate(date) + name} aria-current={date === today ? 'date' : undefined}>
          <header>
            <div className="calendar-day-title">
              <span>{name}</span>
              <time dateTime={date}>{date.slice(5).replace('-', '/')}</time>
            </div>
            {episodes.length > 0 && <span className="calendar-day-count tabular">{episodes.length}</span>}
          </header>
          {episodes.length
            ? <ul>{episodes.map((item) => <CalendarEpisode key={item.tmdb_id + ':' + item.season + ':' + item.episode} item={item} today={today} onSelect={onSelect} />)}</ul>
            : <p className="calendar-empty">暂无更新</p>}
        </section>;
      })}</div>;
    }}</ResourceState>
  </>;
}
