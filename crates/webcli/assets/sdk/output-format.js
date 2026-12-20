import { ArgumentError } from './errors.js';
export const OUTPUT_FORMATS = [
    'table',
    'plain',
    'json',
    'jsonl',
    'yaml',
    'md',
    'csv'
];
export const OUTPUT_FORMAT_HELP = `Output format: ${OUTPUT_FORMATS.join(', ')}`;
export function normalizeOutputFormat(value) {
    const format = value === 'yml' ? 'yaml' : value === 'markdown' ? 'md' : value;
    if (!OUTPUT_FORMATS.includes(format)) {
        throw new ArgumentError(`--format must be one of: ${OUTPUT_FORMATS.join(', ')}. Received: ${JSON.stringify(value)}`);
    }
    return format;
}


//# sourceURL=output-format.ts