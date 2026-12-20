export const COMPOUND_SELECT_OPTIONS_CAP = 50;
export const COMPOUND_LABEL_CAP = 80;
export const COMPOUND_INFO_JS = `
function compoundInfoOf(el) {
  if (!el || !el.tagName) return null;
  const tag = el.tagName;
  const LABEL_CAP = ${COMPOUND_LABEL_CAP};
  const OPTS_CAP = ${COMPOUND_SELECT_OPTIONS_CAP};
  if (tag === 'INPUT') {
    const type = (el.getAttribute('type') || 'text').toLowerCase();
    const FORMATS = {
      'date': 'YYYY-MM-DD',
      'time': 'HH:MM',
      'datetime-local': 'YYYY-MM-DDTHH:MM',
      'month': 'YYYY-MM',
      'week': 'YYYY-W##',
    };
    if (FORMATS[type]) {
      const info = {
        control: type,
        format: FORMATS[type],
        current: (el.value == null ? '' : String(el.value)),
      };
      const min = el.getAttribute('min');
      if (min) info.min = min;
      const max = el.getAttribute('max');
      if (max) info.max = max;
      return info;
    }
    if (type === 'file') {
      const info = {
        control: 'file',
        multiple: !!el.multiple,
        current: [],
      };
      const accept = el.getAttribute('accept');
      if (accept) info.accept = accept;
      try {
        if (el.files && el.files.length) {
          for (let i = 0; i < el.files.length; i++) {
            const name = (el.files[i].name || '').slice(0, LABEL_CAP);
            info.current.push(name);
          }
        }
      } catch (_) {}
      return info;
    }
    return null;
  }
  if (tag === 'SELECT') {
    const multiple = !!el.multiple;
    const options = [];
    const selectedLabels = [];
    let total = 0;
    try {
      const opts = el.options || [];
      total = opts.length;
      // Walk ALL options so \`current\` reflects selections that sit beyond the
      // serialization cap. Only the first OPTS_CAP entries get pushed into
      // options[]; anything past the cap still contributes to selectedLabels
      // so agents see the true current state of big dropdowns.
      for (let i = 0; i < opts.length; i++) {
        const o = opts[i];
        const labelRaw = (o.label != null && o.label !== '') ? o.label : (o.text || '');
        const label = String(labelRaw).trim().slice(0, LABEL_CAP);
        if (i < OPTS_CAP) {
          const entry = { label: label, value: o.value, selected: !!o.selected };
          if (o.disabled) entry.disabled = true;
          options.push(entry);
        }
        if (o.selected) selectedLabels.push(label);
      }
    } catch (_) {}
    return {
      control: 'select',
      multiple: multiple,
      current: multiple ? selectedLabels : (selectedLabels[0] || ''),
      options: options,
      options_total: total,
    };
  }
  return null;
}
`;


//# sourceURL=browser/compound.ts