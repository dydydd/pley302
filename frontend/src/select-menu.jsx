import { useId, useLayoutEffect, useRef, useState } from 'react';
import { Check, ChevronDown } from 'lucide-react';

export function SelectMenu({ options, groups, value, defaultValue, onChange, name, disabled, ...props }) {
  const sections = groups ? Object.entries(groups).map(([label, values]) => [label, Object.entries(values)]) : [['', options]];
  const choices = sections.flatMap(([, items]) => items);
  const [local, setLocal] = useState(defaultValue ?? choices[0]?.[0]);
  const selected = value ?? local;
  const selectedIndex = choices.findIndex(([key]) => key === selected);
  const [active, setActive] = useState(selectedIndex);
  const [open, setOpen] = useState(false);
  const id = useId();
  const trigger = useRef(null);
  const popup = useRef(null);
  const typing = useRef({ text: '', at: 0 });

  useLayoutEffect(() => {
    if (!open || disabled) return;
    const anchor = trigger.current;
    const panel = popup.current;

    function place() {
      const rect = anchor.getBoundingClientRect();
      const width = document.documentElement.clientWidth;
      const height = document.documentElement.clientHeight;
      const below = height - rect.bottom - 12;
      const above = rect.top - 12;
      const flip = below < Math.min(panel.scrollHeight, 240) && above > below;
      const menuWidth = Math.min(Math.max(rect.width, 168), width - 16);
      panel.style.width = menuWidth + 'px';
      panel.style.left = Math.min(Math.max(rect.left, 8), width - menuWidth - 8) + 'px';
      panel.style.maxHeight = Math.min(320, Math.max(44, flip ? above : below)) + 'px';
      panel.style.top = flip ? 'auto' : rect.bottom + 6 + 'px';
      panel.style.bottom = flip ? height - rect.top + 6 + 'px' : 'auto';
    }

    function dismiss(event) {
      if (!anchor.contains(event.target) && !panel.contains(event.target)) setOpen(false);
    }

    panel.showPopover();
    place();
    window.addEventListener('resize', place);
    window.addEventListener('scroll', place, true);
    document.addEventListener('pointerdown', dismiss, true);
    return () => {
      panel.hidePopover();
      window.removeEventListener('resize', place);
      window.removeEventListener('scroll', place, true);
      document.removeEventListener('pointerdown', dismiss, true);
    };
  }, [open, disabled]);

  useLayoutEffect(() => {
    if (!open) return;
    const panel = popup.current;
    const option = document.getElementById(id + '-' + active);
    if (!option) return;
    const menuRect = panel.getBoundingClientRect();
    const optionRect = option.getBoundingClientRect();
    if (optionRect.top < menuRect.top) panel.scrollTop -= menuRect.top - optionRect.top;
    if (optionRect.bottom > menuRect.bottom) panel.scrollTop += optionRect.bottom - menuRect.bottom;
  }, [open, active, id]);

  function show(index = Math.max(selectedIndex, 0)) {
    typing.current = { text: '', at: 0 };
    setActive(index);
    setOpen(true);
  }

  function select(index) {
    const option = choices[index];
    if (!option) return;
    setLocal(option[0]);
    onChange?.(option[0]);
    setOpen(false);
  }

  function keyDown(event) {
    const { key } = event;
    if (key === 'Tab') return setOpen(false);
    if (key === 'Escape' && open) {
      event.preventDefault();
      event.stopPropagation();
      return setOpen(false);
    }
    if (key === 'ArrowDown' || key === 'ArrowUp' || key === 'Home' || key === 'End') {
      event.preventDefault();
      const last = choices.length - 1;
      const next = key === 'Home' ? 0 : key === 'End' ? last
        : open ? Math.min(last, Math.max(0, active + (key === 'ArrowDown' ? 1 : -1)))
          : Math.max(selectedIndex, 0);
      return open ? setActive(next) : show(next);
    }
    if (event.ctrlKey || event.metaKey || event.altKey || key.length !== 1 || key === ' ') return;
    event.preventDefault();
    const now = Date.now();
    const text = (now - typing.current.at < 600 ? typing.current.text : '') + key.toLocaleLowerCase();
    const next = choices.findIndex(([, label]) => label.toLocaleLowerCase().startsWith(text));
    if (next >= 0) open ? setActive(next) : show(next);
    typing.current = { text, at: now };
  }

  let index = 0;
  return <div className="select-menu">
    {name && <input type="hidden" name={name} value={selected ?? ''} disabled={disabled} />}
    <button type="button" ref={trigger} className="select-menu-trigger" role="combobox" aria-expanded={open}
      aria-controls={id} aria-activedescendant={open && active >= 0 ? id + '-' + active : undefined}
      disabled={disabled || !choices.length} onBlur={() => setOpen(false)} onKeyDown={keyDown}
      onClick={(event) => open ? (event.detail ? setOpen(false) : select(active)) : show()} {...props}>
      <span>{choices[selectedIndex]?.[1] ?? '请选择'}</span><ChevronDown size={16} aria-hidden="true" />
    </button>
    <div ref={popup} id={id} popover="manual" role="listbox"
      aria-label={props['aria-label']} aria-labelledby={props['aria-label'] ? undefined : props.id}
      className="select-menu-popup">
      {sections.map(([group, items]) => <div key={group} role={group ? 'group' : 'presentation'} aria-label={group || undefined}>
        {group && <div className="select-menu-group" aria-hidden="true">{group}</div>}
        {items.map(([key, label]) => {
          const optionIndex = index++;
          return <div key={key} id={id + '-' + optionIndex} role="option" aria-selected={key === selected}
            className="select-menu-option" data-active={active === optionIndex}
            onMouseDown={(event) => event.preventDefault()} onClick={() => select(optionIndex)}>
            <span>{label}</span>{key === selected && <Check size={16} aria-hidden="true" />}
          </div>;
        })}
      </div>)}
    </div>
  </div>;
}
