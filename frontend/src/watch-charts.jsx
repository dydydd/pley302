import { useEffect, useMemo, useRef, useState } from 'react';
import { Activity } from 'lucide-react';
import { Badge, Empty, Panel, ResourceState, Table, api, duration, useResource } from './shared.jsx';
import { SelectMenu } from './select-menu.jsx';

const periods = [['7', '近 7 天'], ['30', '近 30 天'], ['90', '近 90 天']];
const weekdays = ['周一', '周二', '周三', '周四', '周五', '周六', '周日'];
const names = new Intl.DisplayNames(['zh-CN'], { type: 'region' });
const levels = [0, 1, 2, 3, 4];
const arrowOffsets = { ArrowUp: -1, ArrowDown: 1, ArrowLeft: -7, ArrowRight: 7 };
const amount = (value, metric) => metric === 'sessions' ? value + ' 次' : duration(value);
const shortDate = (date) => date.slice(5).replace('-', '/');
const intensity = (value, peak) => value > 0 ? Math.max(1, Math.ceil(value / peak * 4)) : 0;

export function WatchPeriod({ value, onChange }) {
  return <SelectMenu aria-label="统计日期范围" value={value} onChange={onChange} options={periods} />;
}

function IntensityLegend({ low, high }) {
  return <div className="watch-intensity-legend" aria-label={'颜色深浅表示' + low + '至' + high}>
    <span>{low}</span>{levels.map((level) => <i aria-hidden="true" data-level={level} key={level} />)}<span>{high}</span>
  </div>;
}

function DayDetails({ days }) {
  return <details className="watch-detail-list">
    <summary>查看每日数据</summary>
    <Table label="每日观影数据" columns={['日期', '观看时长', '播放次数']}>
      {days.map((day) => <tr key={day.date}>
        <th scope="row">{day.date}</th><td>{duration(day.seconds)}</td><td>{day.sessions} 次</td>
      </tr>)}
    </Table>
  </details>;
}

function ViewingHeatmap({ days }) {
  const [selected, setSelected] = useState(null);
  const buttons = useRef([]);
  const index = days.findIndex((day) => day.date === selected);
  const current = index < 0 ? days.length - 1 : index;
  const active = days[current];
  const lead = (new Date(days[0].date + 'T00:00:00Z').getUTCDay() + 6) % 7;
  const peak = Math.max(1, ...days.map((day) => day.seconds));
  const activeDays = days.filter((day) => day.seconds > 0).length;
  const weekCount = Math.ceil((lead + days.length) / 7);
  const months = new Map();
  days.forEach((day, i) => {
    if (i === 0 || day.date.slice(0, 7) !== days[i - 1].date.slice(0, 7)) {
      months.set(Math.floor((lead + i) / 7) + 1, Number(day.date.slice(5, 7)) + ' 月');
    }
  });

  function move(event, from) {
    const offset = arrowOffsets[event.key];
    if (offset === undefined) return;
    event.preventDefault();
    const to = Math.min(days.length - 1, Math.max(0, from + offset));
    setSelected(days[to].date);
    buttons.current[to]?.focus();
  }

  return <Panel title="观看热力图" actions={<Badge>{activeDays} 天有观看记录</Badge>}>
    <div className="panel-body watch-heatmap">
      <div className="watch-chart-scroll">
        <div className="watch-calendar" style={{ '--weeks': weekCount }}>
          <div className="watch-weekdays" aria-hidden="true">{weekdays.map((day) => <span key={day}>{day}</span>)}</div>
          <div className="watch-calendar-months" aria-hidden="true">
            {[...months].map(([week, label]) => <span key={week} style={{ gridColumn: week }}>{label}</span>)}
          </div>
          <div className="watch-calendar-days" role="group" aria-label="每日观看时长热力图">
            {days.map((day, i) => <button type="button" key={day.date}
              ref={(node) => { buttons.current[i] = node; }}
              style={{ gridColumn: 1 + Math.floor((lead + i) / 7), gridRow: 1 + (lead + i) % 7 }}
              data-level={intensity(day.seconds, peak)} aria-pressed={i === current}
              aria-label={day.date + '，' + duration(day.seconds) + '，' + day.sessions + ' 次播放'}
              title={day.date + ' · ' + duration(day.seconds)} tabIndex={i === current ? 0 : -1}
              onClick={() => setSelected(day.date)} onFocus={() => setSelected(day.date)} onKeyDown={(event) => move(event, i)} />)}
          </div>
        </div>
      </div>
      <div className="watch-chart-meta">
        <output aria-live="polite"><strong>{active.date}</strong> · {duration(active.seconds)} · {active.sessions} 次播放</output>
        <IntensityLegend low="时长短" high="时长长" />
      </div>
      <DayDetails days={days} />
    </div>
  </Panel>;
}

function ViewingTrend({ days }) {
  const [metric, setMetric] = useState('seconds');
  const [selected, setSelected] = useState(null);
  const bars = useRef([]);
  const highlighted = days.find((day) => day.date === selected) ?? days.at(-1);
  const peak = Math.max(1, ...days.map((day) => day[metric]));
  const tick = Math.ceil(days.length / 6);

  function move(event, index) {
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
    event.preventDefault();
    const target = Math.max(0, Math.min(days.length - 1, index + (event.key === 'ArrowLeft' ? -1 : 1)));
    bars.current[target]?.focus();
  }

  return <Panel title="播放趋势" actions={<div className="segments" role="group" aria-label="趋势指标">
    {[['seconds', '观看时长'], ['sessions', '播放次数']].map(([key, label]) =>
      <button type="button" key={key} aria-pressed={metric === key} onClick={() => setMetric(key)}>{label}</button>)}
  </div>}>
    <div className="panel-body">
      <div className="watch-chart-meta">
        <output aria-live="polite"><strong>{highlighted.date}</strong> · {amount(highlighted[metric], metric)}</output>
        <span className="muted">峰值 {amount(Math.max(...days.map((day) => day[metric])), metric)}</span>
      </div>
      <div className="watch-chart-scroll">
        <div className="watch-trend" role="group" aria-label="每日播放趋势" style={{ '--days': days.length }}>
          {days.map((day, i) => <button key={day.date} type="button" className="watch-trend-day"
            ref={(node) => { bars.current[i] = node; }}
            tabIndex={day.date === highlighted.date ? 0 : -1} onKeyDown={(event) => move(event, i)}
            aria-pressed={day.date === highlighted.date} aria-label={day.date + '，' + amount(day[metric], metric)}
            title={day.date + ' · ' + amount(day[metric], metric)}
            onClick={() => setSelected(day.date)} onFocus={() => setSelected(day.date)}>
            <span className="watch-trend-column" aria-hidden="true">
              <span style={{ height: (day[metric] / peak * 100) + '%' }} />
            </span>
            <span className="watch-trend-tick" aria-hidden="true">{i % tick === 0 ? shortDate(day.date) : ''}</span>
          </button>)}
        </div>
      </div>
    </div>
  </Panel>;
}

function MediaDistribution({ kinds }) {
  const rows = [['movie', '电影'], ['tv', '电视剧'], ['other', '其他']].map(([key, label]) => ({
    label, ...kinds.find((item) => item.kind === key),
  }));
  const total = rows.reduce((sum, row) => sum + (row.sessions ?? 0), 0);
  return <Panel title="媒体类型分布">
    <div className="panel-body">
      {total ? <ul className="watch-distribution">{rows.map(({ label, sessions = 0, seconds = 0 }) =>
        <li key={label}>
          <div><strong>{label}</strong><span>{sessions} 次 · {duration(seconds)}</span></div>
          <div className="watch-distribution-track" aria-hidden="true"><span style={{ width: (sessions / total * 100) + '%' }} /></div>
        </li>)}</ul> : <Empty icon={Activity}>这段时间没有播放记录。</Empty>}
    </div>
  </Panel>;
}

export function WatchCharts({ resource }) {
  return <ResourceState resource={resource} loading="正在读取观影统计…">{({ days, kinds }) => <>
    <ViewingHeatmap days={days} />
    <div className="watch-summary-grid"><ViewingTrend days={days} /><MediaDistribution kinds={kinds} /></div>
  </>}</ResourceState>;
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
    if (found) onSelect(found[0]);
  }

  return <canvas className="watch-world-map" ref={canvas} role="img"
    aria-label="按观影用户数着色的世界地图。可用国家或地区菜单选择并查看明细。"
    width={map.width * 2} height={map.height * 2} onClick={choose} />;
}

function RegionTable({ regions }) {
  return <Table label="观影地区统计" columns={['地区', '观看用户', '播放次数']}>
    {regions.map((row) => <tr key={row.country + ':' + row.region}>
      <th scope="row">{names.of(row.country)}{row.region && ' · ' + row.region}</th>
      <td>{row.viewers} 人</td><td>{row.sessions} 次</td>
    </tr>)}
  </Table>;
}

function GeographyView({ data, theme }) {
  const [selection, setSelection] = useState('');
  const selected = data.countries.find((row) => row.country === selection);
  const map = useResource(api, '/assets/world-regions.json');
  const rows = selected ? data.regions.filter((row) => row.country === selected.country) : data.regions;
  return <div className="panel-body watch-geography">
    <div className="watch-chart-meta">
      <SelectMenu aria-label="国家或地区" value={selected?.country ?? ''} onChange={setSelection}
        disabled={!data.countries.length}
        options={[[ '', '所有国家和地区' ], ...data.countries.map(({ country }) => [country, names.of(country)])]} />
      <output aria-live="polite">{selected
        ? names.of(selected.country) + ' · ' + selected.viewers + ' 人 · ' + selected.sessions + ' 次播放'
        : data.countries.length + ' 个国家或地区 · ' + data.unlocated_sessions + ' 次播放地区未知'}</output>
    </div>
    <ResourceState resource={map} loading="正在读取地图…">{(base) =>
      <WorldMap map={base} countryStats={data.countries} selected={selected?.country} onSelect={setSelection} theme={theme} />}
    </ResourceState>
    <IntensityLegend low="用户少" high="用户多" />
    {rows.length ? <RegionTable regions={rows.slice(0, 8)} />
      : <p className="muted">当前时段暂无可定位地区的播放记录。</p>}
    {rows.length > 8 && <details className="watch-detail-list"><summary>查看其余 {rows.length - 8} 个地区</summary>
      <RegionTable regions={rows.slice(8)} />
    </details>}
    <div className="watch-map-sources">
      <a href="https://www.naturalearthdata.com/" target="_blank" rel="noreferrer">地图数据 · Natural Earth</a>
      {data.db_ip && <a href="https://db-ip.com" target="_blank" rel="noreferrer">IP Geolocation by DB-IP</a>}
    </div>
  </div>;
}

export function WatchGeography({ resource, theme }) {
  return <Panel title="全站用户地区热力图" actions={<Badge>按地区去重人数</Badge>}>
    <ResourceState resource={resource} loading="正在汇总用户地区…">{(data) =>
      <GeographyView data={data} theme={theme} />}
    </ResourceState>
  </Panel>;
}
