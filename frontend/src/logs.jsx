import { memo, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { ChevronDown, Pause, Play, Search, Terminal, Trash2 } from 'lucide-react';
import { returnToPortal } from './admin-api.js';
import { Badge, Button, Empty, PageHeading, Panel } from './shared.jsx';

const LOG_LIMIT = 1000;
const levels = ['全部', 'ERROR', 'WARN', 'INFO', 'DEBUG', 'TRACE'];
const clock = new Intl.DateTimeFormat('zh-CN', {
  timeZone: 'Asia/Shanghai', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false,
});
const fullClock = new Intl.DateTimeFormat('zh-CN', {
  timeZone: 'Asia/Shanghai', year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', second: '2-digit', fractionalSecondDigits: 3, hour12: false,
});

const LogEntry = memo(function LogEntry({ entry, detailed }) {
  const when = new Date(entry.time);
  const fields = Object.entries(entry.fields ?? {});
  const summary = entry.message || fields.map(([name, value]) => name + '=' + value).join(' ');
  return <details className="log-entry" data-level={entry.level} open={detailed || undefined}>
    <summary className="log-line">
      <time dateTime={when.toISOString()} title={fullClock.format(when)}>{clock.format(when)}</time>
      <span className="log-level" data-level={entry.level}>{entry.level}</span>
      <span className="log-message">{summary}</span>
      <ChevronDown className="log-chevron" size={15} aria-hidden="true" />
    </summary>
    <div className="log-details">
      {entry.message && <p>{entry.message}</p>}
      <dl>
        <div><dt>时间</dt><dd>{fullClock.format(when)} 北京时间</dd></div>
        <div><dt>来源</dt><dd>{entry.target}</dd></div>
        {entry.location && <div><dt>位置</dt><dd>{entry.location}</dd></div>}
        {fields.map(([name, value]) => <div key={name}><dt>{name}</dt><dd>{value}</dd></div>)}
      </dl>
    </div>
  </details>;
});

function LogTabs({ value, counts, onChange, panel }) {
  const buttons = useRef([]);

  function move(event, index) {
    const target = {
      ArrowLeft: (index + levels.length - 1) % levels.length,
      ArrowRight: (index + 1) % levels.length,
      Home: 0,
      End: levels.length - 1,
    }[event.key];
    if (target === undefined) return;
    event.preventDefault();
    onChange(levels[target]);
    buttons.current[target]?.focus();
  }

  return <div className="log-tabs" role="tablist" aria-label="日志级别">
    {levels.map((level, index) => <button key={level} type="button" role="tab"
      id={panel + '-' + index} aria-controls={panel} aria-selected={value === level} tabIndex={value === level ? 0 : -1}
      ref={(node) => { buttons.current[index] = node; }}
      onClick={() => onChange(level)} onKeyDown={(event) => move(event, index)}>
      <span>{level}</span><span className="log-count">{counts.get(level) ?? 0}</span>
    </button>)}
  </div>;
}

export function Logs({ active }) {
  const [paused, setPaused] = useState(false);
  const [state, setState] = useState('连接中');
  const [entries, setEntries] = useState([]);
  const [level, setLevel] = useState('全部');
  const [query, setQuery] = useState('');
  const [detailed, setDetailed] = useState(false);
  const panel = useId();
  const list = useRef(null);
  const follow = useRef(true);
  const { shown, counts } = useMemo(() => {
    const counts = new Map([['全部', entries.length]]);
    const term = query.trim().toLowerCase();
    for (const [, entry] of entries) counts.set(entry.level, (counts.get(entry.level) ?? 0) + 1);
    return {
      counts,
      shown: entries.filter(([, entry]) => {
        if (level !== '全部' && entry.level !== level) return false;
        if (!term) return true;
        if ((entry.message ?? '').toLowerCase().includes(term)) return true;
        if ((entry.target ?? '').toLowerCase().includes(term)) return true;
        return Object.entries(entry.fields ?? {}).some(([k, v]) => (k + '=' + v).toLowerCase().includes(term));
      }),
    };
  }, [entries, level, query]);

  useLayoutEffect(() => {
    if (follow.current && list.current) list.current.scrollTop = list.current.scrollHeight;
  }, [active, shown]);

  useEffect(() => {
    if (!active || paused) return;
    const controller = new AbortController();
    let reconnect;
    let render;
    let queued = [];

    function append(entries) {
      queued = [...queued, ...entries].slice(-LOG_LIMIT);
      if (render == null) render = setTimeout(() => {
        const batch = queued;
        queued = [];
        render = null;
        setEntries((previous) => {
          const merged = new Map(previous);
          for (const [key, entry] of batch) {
            if (!merged.has(key)) merged.set(key, entry);
          }
          return [...merged].slice(-LOG_LIMIT);
        });
      }, 100);
    }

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
              return [[entry.id ?? JSON.stringify(entry), entry]];
            } catch {
              return [];
            }
          });
          if (added.length) append(added);
        }
      } catch {
        if (controller.signal.aborted) return;
      }
      if (!controller.signal.aborted) {
        setState('正在重连');
        reconnect = setTimeout(connect, 2500);
      }
    }
    connect();
    return () => {
      controller.abort();
      clearTimeout(reconnect);
      clearTimeout(render);
    };
  }, [active, paused]);

  if (!active) return null;
  return <>
    <PageHeading eyebrow="LIVE LOGS" title="实时日志" description="流式显示最近 1,000 条服务日志，支持按级别与关键词即时筛选。"
      actions={<>
        <Badge tone={state === '实时更新' && !paused ? 'success' : 'neutral'}>
          <span className={`status-dot ${state === '实时更新' && !paused ? 'status-dot--ok' : 'status-dot--muted'}`} aria-hidden="true" />
          {paused ? '已暂停' : state}
        </Badge>
        <Button icon={Trash2} variant="ghost" disabled={!entries.length} onClick={() => setEntries([])}>清屏</Button>
        <Button variant="primary" icon={paused ? Play : Pause} onClick={() => setPaused(!paused)}>{paused ? '继续' : '暂停'}</Button>
      </>} />
    <Panel title="事件流" actions={<div className="segments" role="group" aria-label="日志详情显示">
      <button type="button" aria-pressed={!detailed} onClick={() => setDetailed(false)}>简洁</button>
      <button type="button" aria-pressed={detailed} onClick={() => setDetailed(true)}>展开详情</button>
    </div>}>
      <div className="log-toolbar">
        <LogTabs value={level} counts={counts} panel={panel} onChange={(next) => {
          follow.current = true;
          setLevel(next);
        }} />
        <label className="search-field log-search"><Search size={15} aria-hidden="true" />
          <input type="search" value={query} onChange={(event) => setQuery(event.target.value)}
            aria-label="筛选日志关键词" placeholder="过滤消息、来源或字段…" />
        </label>
      </div>
      <div className="log-body" ref={list} role="tabpanel" id={panel}
        aria-labelledby={panel + '-' + levels.indexOf(level)} tabIndex={0} onScroll={(event) => {
          const node = event.currentTarget;
          follow.current = node.scrollHeight - node.scrollTop - node.clientHeight < 45;
        }}>
        {shown.length ? shown.map(([key, entry]) => <LogEntry key={key} entry={entry} detailed={detailed} />)
          : <Empty icon={Terminal}>{query.trim() ? '没有匹配关键词的日志。' : level === '全部' ? '等待日志事件…' : '暂时没有 ' + level + ' 日志。'}</Empty>}
      </div>
    </Panel>
  </>;
}
