export function cookiesForUrl(cookies, url) {
    const { hostname, pathname, protocol } = new URL(url);
    if (protocol !== 'https:' && protocol !== 'http:') return [];
    const now = Date.now() / 1000;
    return cookies.filter((cookie)=>{
        const domain = cookie.domain?.toLowerCase();
        if (!domain || !cookie.name || cookie.secure && protocol !== 'https:') return false;
        if (cookie.expirationDate !== undefined && cookie.expirationDate <= now) return false;
        if (domain.startsWith('.') ? hostname !== domain.slice(1) && !hostname.endsWith(domain) : hostname !== domain) return false;
        const scope = cookie.path || '/';
        return pathname === scope || pathname.startsWith(scope.endsWith('/') ? scope : scope + '/');
    });
}
export function formatCookieHeader(cookies) {
    return cookies.map((cookie)=>`${cookie.name}=${cookie.value}`).join('; ');
}
export function isCookie(value) {
    if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
    const cookie = value;
    return typeof cookie.name === 'string' && typeof cookie.value === 'string' && typeof cookie.domain === 'string' && cookie.domain.length > 0 && (cookie.path === undefined || typeof cookie.path === 'string') && (cookie.secure === undefined || typeof cookie.secure === 'boolean') && (cookie.expirationDate === undefined || Number.isFinite(cookie.expirationDate));
}
export function matchesCookieDomain(cookieDomain, targetDomain) {
    const normalizedCookieDomain = cookieDomain.replace(/^\./, '').toLowerCase();
    const normalizedTargetDomain = targetDomain.replace(/^\./, '').toLowerCase();
    return normalizedTargetDomain === normalizedCookieDomain || normalizedCookieDomain.endsWith(`.${normalizedTargetDomain}`);
}
export function cookieHeaderForUrl(cookies, url) {
    return formatCookieHeader(cookiesForUrl(cookies, url));
}


//# sourceURL=browser/cookies.ts