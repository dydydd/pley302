import { useEffect, useMemo, useRef, useState } from 'react';
import { Activity, CalendarDays, Globe2, X } from 'lucide-react';
import { Badge, Button, Empty, Panel, ResourceState, api, duration, useResource } from './shared.jsx';
import { SelectMenu } from './select-menu.jsx';

const periods = [['7', '近 7 天'], ['30', '近 30 天'], ['90', '近 90 天']];
const weekdayNames = ['周日', '周一', '周二', '周三', '周四', '周五', '周六'];
const names = new Intl.DisplayNames(['zh-CN'], { type: 'region' });
const levels = [0, 1, 2, 3, 4];
const amount = (value, metric) => metric === 'sessions' ? value + ' 次' : duration(value);
const shortDate = (date) => date.slice(5).replace('-', '/');
const weekdayOf = (date) => weekdayNames[new Date(date + 'T00:00:00Z').getUTCDay()];
const intensity = (value, peak) => value > 0 ? Math.max(1, Math.ceil(value / peak * 4)) : 0;

export function summarizeWatchDays(days = []) {
  let totalSeconds = 0;
  let totalSessions = 0;
  let activeDays = 0;
  let peakSeconds = 0;
  let streak = 0;
  let longestStreak = 0;
  for (const day of days) {
    totalSeconds += day.seconds;
    totalSessions += day.sessions;
    if (day.seconds > 0 || day.sessions > 0) {
      activeDays += 1;
      streak += 1;
      if (streak > longestStreak) longestStreak = streak;
    } else {
      streak = 0;
    }
    if (day.seconds > peakSeconds) peakSeconds = day.seconds;
  }
  return {
    totalSeconds,
    totalSessions,
    activeDays,
    dayCount: days.length,
    peakSeconds,
    longestStreak,
    dailyAvgSeconds: days.length ? Math.round(totalSeconds / days.length) : 0,
    avgSessionSeconds: totalSessions ? Math.round(totalSeconds / totalSessions) : 0,
  };
}

export function WatchPeriod({ value, onChange }) {
  return <div className="segments" role="group" aria-label="统计日期范围">
    {periods.map(([key, label]) => (
      <button type="button" key={key} aria-pressed={value === key} onClick={() => onChange(key)}>{label}</button>
    ))}
  </div>;
}

function IntensityLegend({ low, high }) {
  return <div className="watch-intensity-legend" aria-label={'颜色深浅表示' + low + '至' + high}>
    <span>{low}</span>{levels.map((level) => <i aria-hidden="true" data-level={level} key={level} />)}<span>{high}</span>
  </div>;
}

function ViewingTrend({ days, selectedDate, onSelectDate }) {
  const [metric, setMetric] = useState('seconds');
  const bars = useRef([]);
  const highlighted = days.find((day) => day.date === selectedDate) ?? days.at(-1);
  const rawPeak = Math.max(0, ...days.map((day) => day[metric]));
  const peak = Math.max(1, rawPeak);
  const total = days.reduce((sum, day) => sum + day[metric], 0);
  const average = days.length ? Math.round(total / days.length) : 0;
  const tick = Math.max(1, Math.ceil(days.length / 7));

  function move(event, index) {
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
    event.preventDefault();
    const target = Math.max(0, Math.min(days.length - 1, index + (event.key === 'ArrowLeft' ? -1 : 1)));
    onSelectDate(days[target].date);
    bars.current[target]?.focus();
  }

  return <Panel title="播放趋势" className="watch-panel" actions={<div className="segments" role="group" aria-label="趋势指标">
    {[['seconds', '观看时长'], ['sessions', '播放次数']].map(([key, label]) =>
      <button type="button" key={key} aria-pressed={metric === key} onClick={() => setMetric(key)}>{label}</button>)}
  </div>}>
    <div className="panel-body watch-trend-body">
      <div className="watch-readout-bar">
        <output className="watch-readout-focus" aria-live="polite">
          <span className="watch-readout-date">{highlighted.date}</span>
          <strong>{amount(highlighted[metric], metric)}</strong>
          <small className="muted">
            {metric === 'seconds' ? highlighted.sessions + ' 次播放' : duration(highlighted.seconds)}
          </small>
        </output>
        <div className="watch-readout-stats tabular">
          <span>日均 <b>{amount(average, metric)}</b></span>
          <span>峰值 <b>{amount(rawPeak, metric)}</b></span>
        </div>
      </div>

      <div className="watch-chart-stage">
        <div className="watch-gridlines" aria-hidden="true">
          <div><span>{rawPeak ? amount(rawPeak, metric) : ''}</span></div>
          <div><span>{rawPeak > 1 ? amount(Math.round(rawPeak / 2), metric) : ''}</span></div>
          <div />
        </div>
        <div className="watch-chart-scroll">
          <div className="watch-trend" role="group" aria-label="每日播放趋势" style={{ '--days': days.length }}>
            {days.map((day, i) => {
              const active = day.date === highlighted.date;
              const value = day[metric];
              const pct = rawPeak > 0 ? Math.max(value > 0 ? 4 : 0, value / peak * 100) : 0;
              return <button key={day.date} type="button" className="watch-trend-day"
                ref={(node) => { bars.current[i] = node; }}
                tabIndex={active ? 0 : -1} onKeyDown={(event) => move(event, i)}
                aria-pressed={active} aria-label={day.date + '，' + amount(value, metric)}
                title={day.date + ' · ' + duration(day.seconds) + ' · ' + day.sessions + ' 次'}
                onClick={() => onSelectDate(day.date)} onMouseEnter={() => onSelectDate(day.date)} onFocus={() => onSelectDate(day.date)}>
                <span className="watch-trend-column" aria-hidden="true">
                  <span className={value > 0 ? 'watch-bar' : 'watch-bar watch-bar--zero'} style={{ height: value > 0 ? pct + '%' : '2px' }} />
                </span>
                <span className="watch-trend-tick" aria-hidden="true">{i % tick === 0 || i === days.length - 1 ? shortDate(day.date) : ''}</span>
              </button>;
            })}
          </div>
        </div>
      </div>
    </div>
  </Panel>;
}

const kindSpecs = [
  ['movie', '电影', 'movie'],
  ['tv', '电视剧', 'tv'],
  ['other', '其他', 'other'],
];

function MediaDistribution({ kinds, summary }) {
  const rows = kindSpecs.map(([key, label, tone]) => ({
    key, label, tone, sessions: 0, seconds: 0, ...kinds.find((item) => item.kind === key),
  }));
  const totalSessions = rows.reduce((sum, row) => sum + row.sessions, 0);
  const totalSeconds = rows.reduce((sum, row) => sum + row.seconds, 0);

  return <Panel title="媒体构成" className="watch-panel" actions={totalSessions > 0 && <span className="muted tabular">{totalSessions} 次播放</span>}>
    <div className="panel-body watch-dist-body">
      {totalSessions > 0 ? <>
        <div className="watch-stacked-bar" role="img" aria-label={rows.map((r) => `${r.label} ${Math.round(r.sessions / totalSessions * 100)}%`).join('，')}>
          {rows.filter((row) => row.sessions > 0).map((row) => (
            <span key={row.key} className={`watch-stacked-seg watch-stacked-seg--${row.tone}`}
              style={{ width: (row.sessions / totalSessions * 100) + '%' }}
              title={`${row.label} · ${row.sessions} 次 (${Math.round(row.sessions / totalSessions * 100)}%)`} />
          ))}
        </div>
        <ul className="watch-distribution">
          {rows.map((row) => {
            const pct = Math.round(row.sessions / totalSessions * 100);
            const timePct = totalSeconds > 0 ? Math.round(row.seconds / totalSeconds * 100) : 0;
            return <li key={row.key}>
              <div className="watch-dist-row">
                <span className="watch-dist-name">
                  <i className={`watch-dot watch-dot--${row.tone}`} aria-hidden="true" />
                  <strong>{row.label}</strong>
                </span>
                <span className="watch-dist-pct tabular">{pct}%</span>
              </div>
              <div className="watch-dist-sub tabular">
                <span>{row.sessions} 次播放</span>
                <span>{duration(row.seconds)} · 占时长 {timePct}%</span>
              </div>
            </li>;
          })}
        </ul>
      </> : <Empty icon={Activity}>当前时段暂无播放记录。</Empty>}

      <div className="watch-insights">
        <div>
          <span className="muted">单次平均观看</span>
          <strong className="tabular">{summary.totalSessions ? duration(summary.avgSessionSeconds) : '—'}</strong>
        </div>
        <div>
          <span className="muted">最长连续活跃</span>
          <strong className="tabular">{summary.longestStreak ? summary.longestStreak + ' 天' : '—'}</strong>
        </div>
      </div>
    </div>
  </Panel>;
}

function DailyBreakdown({ days, selectedDate, onSelectDate }) {
  const [onlyActive, setOnlyActive] = useState(true);
  const peak = Math.max(1, ...days.map((day) => day.seconds));
  const list = useMemo(() => {
    const ordered = [...days].reverse();
    return onlyActive ? ordered.filter((day) => day.seconds > 0 || day.sessions > 0) : ordered;
  }, [days, onlyActive]);

  return <Panel title="每日观影明细" className="watch-panel" actions={<div className="segments" role="group" aria-label="筛选明细日期">
    <button type="button" aria-pressed={onlyActive} onClick={() => setOnlyActive(true)}>有记录</button>
    <button type="button" aria-pressed={!onlyActive} onClick={() => setOnlyActive(false)}>全部</button>
  </div>}>
    <div className="watch-daily-scroll">
      {list.length ? <ul className="watch-daily-list">
        {list.map((day) => {
          const active = day.date === selectedDate;
          const pct = day.seconds > 0 ? Math.max(3, day.seconds / peak * 100) : 0;
          return <li key={day.date}>
            <button type="button" className={`watch-daily-row ${active ? 'watch-daily-row--active' : ''}`}
              onClick={() => onSelectDate(day.date)}>
              <span className="watch-daily-date">
                <time className="tabular">{day.date}</time>
                <small className="muted">{weekdayOf(day.date)}</small>
              </span>
              <span className="watch-daily-track" aria-hidden="true">
                {pct > 0 && <span style={{ width: pct + '%' }} />}
              </span>
              <strong className="tabular">{duration(day.seconds)}</strong>
              <span className="muted tabular">{day.sessions} 次</span>
            </button>
          </li>;
        })}
      </ul> : <Empty icon={CalendarDays}>{onlyActive ? '这段时间没有活跃观影日期。' : '暂无日期数据。'}</Empty>}
    </div>
  </Panel>;
}

export function WatchCharts({ resource }) {
  const [selectedDate, setSelectedDate] = useState(null);
  return <ResourceState resource={resource} loading="正在读取观影统计…">{({ days, kinds }) => {
    if (!days?.length) return <Panel title="观影分析"><Empty icon={Activity}>暂无统计数据。</Empty></Panel>;
    const summary = summarizeWatchDays(days);
    const activeDate = days.some((day) => day.date === selectedDate) ? selectedDate : days.at(-1).date;
    return <div className="watch-analytics-stack">
      <div className="watch-summary-grid">
        <ViewingTrend days={days} selectedDate={activeDate} onSelectDate={setSelectedDate} />
        <MediaDistribution kinds={kinds ?? []} summary={summary} />
      </div>
      <DailyBreakdown days={days} selectedDate={activeDate} onSelectDate={setSelectedDate} />
    </div>;
  }}</ResourceState>;
}

function WorldMap({ map, countryStats, selected, onSelect, theme }) {
  const canvas = useRef(null);
  const paths = useMemo(() => map.regions.map(([code, path]) => [code, new Path2D(path)]), [map]);
  const counts = useMemo(() => new Map(countryStats.map((row) => [row.country, row.viewers])), [countryStats]);
  const peak = Math.max(1, ...counts.values());

  useEffect(() => {
    const node = canvas.current;
    const ctx = node.getContext('2d');
    if (!ctx) return;
    const style = getComputedStyle(node);
    const color = (level) => style.getPropertyValue('--watch-map-' + level).trim();
    ctx.setTransform(2, 0, 0, 2, 0, 0);
    ctx.clearRect(0, 0, map.width, map.height);
    ctx.lineWidth = 0.55;
    ctx.strokeStyle = style.getPropertyValue('--surface').trim();
    for (const [code, shape] of paths) {
      ctx.fillStyle = color(intensity(counts.get(code) ?? 0, peak));
      ctx.fill(shape, 'evenodd');
      ctx.stroke(shape);
    }
    const focused = paths.find(([code]) => code === selected);
    if (focused) {
      ctx.strokeStyle = style.getPropertyValue('--ink').trim();
      ctx.lineWidth = 1.6;
      ctx.stroke(focused[1]);
    }
  }, [paths, counts, peak, map, selected, theme]);

  function choose(event) {
    const node = canvas.current;
    const ctx = node.getContext('2d');
    if (!ctx) return;
    const bounds = node.getBoundingClientRect();
    const x = (event.clientX - bounds.left) * node.width / bounds.width;
    const y = (event.clientY - bounds.top) * node.height / bounds.height;
    const found = paths.find(([code, shape]) => counts.has(code) && ctx.isPointInPath(shape, x, y, 'evenodd'));
    if (found) onSelect(found[0] === selected ? '' : found[0]);
  }

  return <canvas className="watch-world-map" ref={canvas} role="img"
    aria-label="按观影用户数着色的世界地图。点击国家或使用右侧菜单筛选地区明细。"
    width={map.width * 2} height={map.height * 2} onClick={choose} />;
}

function GeographyView({ data, theme }) {
  const [selection, setSelection] = useState('');
  const selected = data.countries.find((row) => row.country === selection);
  const map = useResource(api, '/assets/world-regions.json');
  const rows = selected ? data.regions.filter((row) => row.country === selected.country) : data.regions;
  const maxViewers = Math.max(1, ...rows.map((row) => row.viewers));

  return <div className="watch-geo-grid">
    <div className="watch-geo-map-pane">
      <ResourceState resource={map} loading="正在读取世界地图…">{(base) =>
        <WorldMap map={base} countryStats={data.countries} selected={selected?.country} onSelect={setSelection} theme={theme} />}
      </ResourceState>
      <div className="watch-geo-map-foot">
        <div className="watch-map-sources">
          <a href="https://www.naturalearthdata.com/" target="_blank" rel="noreferrer">Natural Earth</a>
          {data.db_ip && <a href="https://db-ip.com" target="_blank" rel="noreferrer">DB-IP</a>}
        </div>
        <IntensityLegend low="人少" high="人多" />
      </div>
    </div>

    <div className="watch-geo-list-pane">
      <div className="watch-geo-controls">
        <SelectMenu aria-label="筛选国家或地区" value={selected?.country ?? ''} onChange={setSelection}
          disabled={!data.countries.length}
          options={[[ '', '所有国家和地区' ], ...data.countries.map(({ country }) => [country, names.of(country)])]} />
        {selected && <Button variant="ghost" icon={X} className="icon-button" aria-label="清除地区筛选" onClick={() => setSelection('')} />}
      </div>
      <output className="watch-geo-summary muted tabular" aria-live="polite">
        {selected
          ? `${names.of(selected.country)} · ${selected.viewers} 人 · ${selected.sessions} 次播放`
          : `${data.countries.length} 个国家/地区 · ${data.unlocated_sessions} 次地区未知`}
      </output>
      {rows.length ? <ol className="watch-region-list">
        {rows.map((row, idx) => (
          <li key={row.country + ':' + row.region}>
            <div className="watch-region-head">
              <span className="watch-region-name">
                <span className="watch-region-rank tabular">{idx + 1}</span>
                <strong>{names.of(row.country)}{row.region && ' · ' + row.region}</strong>
              </span>
              <span className="watch-region-nums tabular"><b>{row.viewers} 人</b> · {row.sessions} 次</span>
            </div>
            <div className="watch-region-track" aria-hidden="true">
              <span style={{ width: Math.max(4, row.viewers / maxViewers * 100) + '%' }} />
            </div>
          </li>
        ))}
      </ol> : <Empty icon={Globe2}>当前时段暂无可定位地区的播放记录。</Empty>}
    </div>
  </div>;
}

export function WatchGeography({ resource, theme }) {
  return <Panel title="用户地区分布" className="watch-panel" actions={<Badge>按地区去重人数 · 点击地图可筛选</Badge>}>
    <ResourceState resource={resource} loading="正在汇总用户地区…">{(data) =>
      <GeographyView data={data} theme={theme} />}
    </ResourceState>
  </Panel>;
}
