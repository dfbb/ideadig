import { requestTarget } from '../../observation/redaction.js';
import { DEFAULT_BROWSER_FETCH_TIMEOUT_MS, DEFAULT_FETCH_TIMEOUT_MS } from '../../constants.js';
import { ArgumentError, CliError, getErrorMessage } from '../../errors.js';
import { log } from '../../logger.js';
import { evaluateOnce } from '../../browser/utils.js';
import { prepareTemplate, render } from '../template.js';
import { isRecord, mapConcurrent } from '../../utils.js';
function renderBody(value, ctx, ancestors = new Set()) {
    if (!Array.isArray(value) && !isRecord(value)) return render(value, ctx);
    if (ancestors.has(value)) throw new ArgumentError('Fetch body must not contain circular references.');
    ancestors.add(value);
    try {
        return Array.isArray(value) ? value.map((item)=>renderBody(item, ctx, ancestors)) : Object.fromEntries(Object.entries(value).map(([key, item])=>[
                key,
                renderBody(item, ctx, ancestors)
            ]));
    } finally{
        ancestors.delete(value);
    }
}
function prepareRequest(urlTemplate, method, params, ctx) {
    const queryParams = isRecord(params.params) ? params.params : {};
    const headers = isRecord(params.headers) ? params.headers : {};
    const renderedParams = {};
    for (const [k, v] of Object.entries(queryParams))renderedParams[k] = String(render(v, ctx));
    const renderedHeaders = {};
    for (const [k, v] of Object.entries(headers))renderedHeaders[k] = String(render(v, ctx));
    let url = String(urlTemplate.render(ctx));
    if (!url.trim()) throw new ArgumentError('Fetch requires a non-empty URL.');
    if (Object.keys(renderedParams).length > 0) {
        const qs = new URLSearchParams(renderedParams).toString();
        const fragmentAt = url.indexOf('#');
        const base = fragmentAt < 0 ? url : url.slice(0, fragmentAt);
        const fragment = fragmentAt < 0 ? '' : url.slice(fragmentAt);
        url = `${base}${base.includes('?') ? '&' : '?'}${qs}${fragment}`;
    }
    const request = {
        url,
        method,
        headers: renderedHeaders
    };
    if ('body' in params) {
        try {
            request.body = JSON.stringify(renderBody(params.body, ctx), (_key, value)=>{
                if (value === undefined || typeof value === 'function' || typeof value === 'symbol' || typeof value === 'number' && !Number.isFinite(value)) {
                    throw new ArgumentError('Fetch body contains a non-JSON value. Supply a value or use an explicit null.');
                }
                return value;
            });
        } catch (error) {
            if (error instanceof ArgumentError) throw error;
            throw new ArgumentError('Fetch body must be JSON-serializable.', getErrorMessage(error));
        }
        if (!Object.keys(renderedHeaders).some((key)=>key.toLowerCase() === 'content-type')) {
            renderedHeaders['Content-Type'] = 'application/json';
        }
    }
    return request;
}
async function fetchSingle(page, request, timeoutMs) {
    const { url, method, headers, body } = request;
    if (page === null) {
        const signal = AbortSignal.timeout(timeoutMs ?? DEFAULT_FETCH_TIMEOUT_MS);
        try {
            const resp = await fetch(url, {
                method,
                headers,
                ...body !== undefined ? {
                    body
                } : {},
                signal
            });
            if (!resp.ok) {
                await resp.body?.cancel().catch(()=>{});
                throw new CliError('FETCH_ERROR', `HTTP ${resp.status} ${resp.statusText} from ${requestTarget(url)}`);
            }
            return method === 'HEAD' || resp.status === 204 || resp.status === 205 ? null : await resp.json();
        } catch (error) {
            if (error instanceof CliError) throw error;
            if (!signal.aborted) throw new CliError('FETCH_ERROR', getErrorMessage(error), 'Check the endpoint and the response format.');
            throw new CliError('FETCH_ERROR', 'Fetch timed out before the response completed.', 'Check the endpoint or increase the fetch step timeout in seconds.');
        }
    }
    return page.fetchJson(url, {
        method,
        headers,
        ...timeoutMs !== undefined ? {
            timeoutMs
        } : {},
        ...body !== undefined ? {
            body: JSON.parse(body)
        } : {}
    });
}
async function fetchBatchInBrowser(page, requests, concurrency, timeoutMs = DEFAULT_BROWSER_FETCH_TIMEOUT_MS) {
    const source = `
    async () => {
      const requests = JSON.parse(${JSON.stringify(JSON.stringify(requests))});
      const concurrency = ${concurrency};

      const results = new Array(requests.length);
      let idx = 0;

      async function worker() {
        while (idx < requests.length) {
          const i = idx++;
          const { url, method, headers, body } = requests[i];
          try {
            const resp = await fetch(url, {
              method, headers, credentials: "include", signal: AbortSignal.timeout(${timeoutMs}),
              ...(body !== undefined ? { body } : {}),
            });
            if (!resp.ok) {
              await resp.body?.cancel().catch(() => {});
              results[i] = { error: 'HTTP ' + resp.status + ' ' + resp.statusText, http: true };
              continue;
            }
            const value = method === 'HEAD' || resp.status === 204 || resp.status === 205 ? null : await resp.json();
            results[i] = { value };
          } catch (e) {
            results[i] = { error: e instanceof Error ? e.message : String(e) };
          }
        }
      }

      const workers = Array.from({ length: Math.min(concurrency, requests.length) }, () => worker());
      await Promise.all(workers);
      return results;
    }
  `;
    const results = [
        'GET',
        'HEAD'
    ].includes(requests[0].method) ? await page.evaluate(source) : await evaluateOnce(page, source);
    return results.map((entry, index)=>{
        if ('value' in entry) return entry.value;
        const target = requestTarget(requests[index].url);
        const error = entry.http ? `${entry.error} from ${target}` : entry.error;
        log.warn(`Batch fetch failed for ${target}: ${error}`);
        return {
            error
        };
    });
}
export async function stepFetch(page, params, data, args) {
    const paramObject = isRecord(params) ? params : {};
    const urlOrObj = typeof params === 'string' ? params : paramObject.url ?? '';
    const method = typeof paramObject.method === 'string' ? paramObject.method.toUpperCase() : 'GET';
    const urlTemplate = prepareTemplate(String(urlOrObj), 'Fetch URL');
    if ('body' in paramObject && (method === 'GET' || method === 'HEAD')) {
        throw new ArgumentError(`Fetch body is not supported for ${method}. Set method to POST, PUT, PATCH, or DELETE.`);
    }
    if (paramObject.forEach !== undefined && typeof paramObject.forEach !== 'boolean') {
        throw new ArgumentError('Fetch forEach must be a boolean.');
    }
    if (paramObject.forEach === true && !Array.isArray(data)) {
        throw new ArgumentError('Fetch forEach requires array data from the preceding step.');
    }
    let timeoutMs;
    if (paramObject.timeout !== undefined) {
        const seconds = paramObject.timeout;
        if (typeof seconds !== 'number' || !Number.isFinite(seconds) || seconds <= 0 || seconds * 1000 > 2_147_483_647) {
            throw new ArgumentError('Fetch timeout must be a positive number of seconds within the timer range.');
        }
        timeoutMs = Math.ceil(seconds * 1000);
    }
    if (Array.isArray(data) && (paramObject.forEach ?? urlTemplate.referencesRow())) {
        const concurrency = paramObject.concurrency === undefined ? 5 : paramObject.concurrency;
        if (typeof concurrency !== 'number' || !Number.isInteger(concurrency) || concurrency < 1) {
            throw new ArgumentError(`Concurrency limit must be a positive integer. Received: "${String(concurrency)}"`);
        }
        const requests = data.map((item, index)=>prepareRequest(urlTemplate, method, paramObject, {
                args,
                data,
                item,
                index
            }));
        if (requests.length === 0) return [];
        if (page !== null) return fetchBatchInBrowser(page, requests, concurrency, timeoutMs);
        return mapConcurrent(requests, concurrency, async (request)=>{
            try {
                return await fetchSingle(null, request, timeoutMs);
            } catch (error) {
                const message = getErrorMessage(error);
                log.warn(`Batch fetch failed for ${requestTarget(request.url)}: ${message}`);
                return {
                    error: message
                };
            }
        });
    }
    return fetchSingle(page, prepareRequest(urlTemplate, method, paramObject, {
        args,
        data
    }), timeoutMs);
}


//# sourceURL=pipeline/steps/fetch.ts