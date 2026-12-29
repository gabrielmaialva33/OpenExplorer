const ui = require("@rune/ui");
const oe = require("@openexplorer");

const VIDEO_EXTS = new Set([
    "mkv", "mp4", "avi", "webm", "mov", "m4v", "wmv", "flv", "ts", "m2ts", "mpg", "mpeg", "ogm",
]);
const SUB_EXTS = new Set(["srt", "ass", "ssa", "vtt", "sub", "idx"]);

const CATEGORIES = [
    { id: "filmes", label: "Filmes", provider: "tmdb", mediaType: "movie", defaultSeason: false, tag: "tmdb-movie" },
    { id: "series", label: "Séries", provider: "tmdb", mediaType: "tv", defaultSeason: true, tag: "tmdb-tv" },
    { id: "desenhos", label: "Desenhos", provider: "tmdb", mediaType: "tv", defaultSeason: true, tag: "tmdb-tv" },
    { id: "novelas", label: "Novelas", provider: "tmdb", mediaType: "tv", defaultSeason: true, tag: "tmdb-tv" },
    { id: "animes", label: "Animes", provider: "anilist", mediaType: "anime", defaultSeason: false, tag: "anilist" },
];

const QUALITY_PATTERNS = [
    { re: /\b(?:2160p|4k|uhd)\b/i, tag: "4K" },
    { re: /\b1080p\b/i, tag: "1080p" },
    { re: /\b720p\b/i, tag: "720p" },
    { re: /\b480p\b/i, tag: "480p" },
    { re: /\bdual[\s._-]*audio\b|\bdual\b/i, tag: "DUAL" },
    { re: /\bdublado\b|\bdub\b/i, tag: "DUBLADO" },
    { re: /\blegendado\b|\bleg\b/i, tag: "LEGENDADO" },
    { re: /\bpt[\s._-]*br\b/i, tag: "PT-BR" },
    { re: /\b(?:hevc|x265|h\.?265)\b/i, tag: "HEVC" },
    { re: /\b(?:x264|h\.?264|avc)\b/i, tag: "x264" },
    { re: /\bav1\b/i, tag: "AV1" },
    { re: /\b10[\s._-]*bits?\b/i, tag: "10bit" },
    { re: /\b(?:bd[\s._-]*remux|remux)\b/i, tag: "BDRemux" },
    { re: /\bweb[\s._-]*dl\b/i, tag: "WEB-DL" },
    { re: /\bweb[\s._-]*rip\b/i, tag: "WEBRip" },
    { re: /\bblu[\s._-]*ray\b|\bbdrip\b|\bbd\b/i, tag: "BluRay" },
    { re: /\bdvd[\s._-]*rip\b/i, tag: "DVDRip" },
    { re: /\bhdtv\b/i, tag: "HDTV" },
    { re: /\bhdr10?\b|\bdolby[\s._-]*vision\b/i, tag: "HDR" },
    { re: /\baac\b/i, tag: "AAC" },
    { re: /\bflac\b/i, tag: "FLAC" },
];

const MAX_CACHE_ENTRIES = 40;
const MAX_CACHE_UTF8_BYTES = 32000;
const MAX_SEGMENT_LEN = 180;
const MAX_MATCHES = 6;

const RESERVED_WIN_NAMES = new Set([
    "CON", "PRN", "AUX", "NUL",
    "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
]);

const BIDI_AND_CTRL_RE = /[\u0000-\u001F\u007F-\u009F\u061C\u200E\u200F\u202A-\u202E\u2066-\u2069]/g;
const TRAILING_TAG_RE = /^(.*?)\s+(\[(?:tmdb-(?:movie|tv)|anilist)-\d+\])$/;

function categoryById(id) {
    return CATEGORIES.find((c) => c.id === id) || CATEGORIES[0];
}

function extOf(name) {
    const dot = String(name || "").lastIndexOf(".");
    if (dot <= 0 || dot === name.length - 1) return "";
    return name.slice(dot + 1).toLowerCase();
}

function stemOf(name) {
    const dot = String(name || "").lastIndexOf(".");
    return dot <= 0 ? String(name || "") : String(name || "").slice(0, dot);
}

function isMediaFile(name) {
    const ext = extOf(name);
    return VIDEO_EXTS.has(ext) || SUB_EXTS.has(ext);
}

function isVideoName(name) {
    return VIDEO_EXTS.has(extOf(name));
}

function isSubName(name) {
    return SUB_EXTS.has(extOf(name));
}

function joinPath(base, name) {
    if (base.endsWith("/") || base.endsWith("\\")) return base + name;
    const sep = base.includes("\\") && !base.includes("/") ? "\\" : "/";
    return base + sep + name;
}

function formatBytes(bytes) {
    const n = Number(bytes) || 0;
    if (n <= 0) return "";
    if (n < 1024) return `${n} B`;
    const kb = n / 1024;
    if (kb < 1024) return `${kb.toFixed(0)} KB`;
    const mb = kb / 1024;
    if (mb < 1024) return `${mb.toFixed(1)} MB`;
    return `${(mb / 1024).toFixed(2).replace(".", ",")} GB`;
}

function pad2(n) {
    const v = Math.max(0, Math.floor(Number(n) || 0));
    return v < 10 ? `0${v}` : String(v);
}

function normQuery(q) {
    return String(q || "")
        .normalize("NFD")
        .replace(/[\u0300-\u036f]/g, "")
        .toLowerCase()
        .replace(/\s+/g, " ")
        .trim();
}

function sanitizeSegment(raw, maxLen) {
    const limit = typeof maxLen === "number" && maxLen > 0 ? maxLen : MAX_SEGMENT_LEN;
    let s = String(raw || "");
    s = s.replace(BIDI_AND_CTRL_RE, "");
    s = s.replace(/\s*:\s*/g, " - ");
    s = s.replace(/[/\\|]/g, " - ");
    s = s.replace(/[*?"<>]/g, "");
    s = s.replace(/\s+/g, " ").trim();
    s = s.replace(/[. ]+$/g, "").trim();
    if (!s) return "";

    const tagMatch = s.match(TRAILING_TAG_RE);
    if (tagMatch) {
        const suffix = ` ${tagMatch[2]}`;
        let base = tagMatch[1].replace(/[. ]+$/g, "").trim();
        const maxBase = Math.max(1, limit - suffix.length);
        if (base.length > maxBase) {
            base = base.slice(0, maxBase).replace(/[. ]+$/g, "").trim();
        }
        s = `${base || "Item"}${suffix}`;
    } else if (s.length > limit) {
        s = s.slice(0, limit).replace(/[. ]+$/g, "").trim();
    }

    if (s === "." || s === "..") return `${s}_`;
    const dot = s.indexOf(".");
    const rawStem = dot >= 0 ? s.slice(0, dot) : s;
    const winStem = rawStem.trimEnd().toUpperCase();
    if (RESERVED_WIN_NAMES.has(winStem)) {
        s = dot >= 0 ? `${rawStem.trimEnd()}_${s.slice(dot)}` : `${s}_`;
    }
    return s;
}

function buildFolderName(match) {
    if (!match) return "";
    const cat = match.provider === "anilist"
        ? "anilist"
        : match.mediaType === "tv"
          ? "tmdb-tv"
          : "tmdb-movie";
    const title = String(match.title || "").trim() || "Sem título";
    const yr = match.year && Number.isFinite(Number(match.year)) ? ` (${Number(match.year)})` : "";
    return sanitizeSegment(`${title}${yr} [${cat}-${match.id}]`, MAX_SEGMENT_LEN);
}

function seasonLabel(num) {
    const n = num && Number.isFinite(Number(num)) && Number(num) > 0 ? Number(num) : 1;
    return `Temporada ${pad2(n)}`;
}

function seasonNumFromText(text, fallback) {
    const m = String(text || "").match(/(\d{1,2})/);
    if (m) {
        const n = Number.parseInt(m[1], 10);
        if (n >= 1) return n;
    }
    return fallback && Number.isFinite(Number(fallback)) && Number(fallback) > 0 ? Number(fallback) : 1;
}

function extractExplicitOverride(input) {
    let m = input.match(/[\[{]\s*tmdb[\s:_-]+(movie|tv)[\s:_-]+(\d+)\s*[\]}]/i);
    if (m) {
        return {
            override: { provider: "tmdb", mediaType: m[1].toLowerCase(), id: m[2] },
            cleaned: input.replace(m[0], " "),
        };
    }
    m = input.match(/[\[{]\s*anilist[\s:_-]+(\d+)\s*[\]}]/i);
    if (m) {
        return {
            override: { provider: "anilist", mediaType: "anime", id: m[1] },
            cleaned: input.replace(m[0], " "),
        };
    }
    return { override: null, cleaned: input };
}

function extractQualityTags(input) {
    const tags = [];
    for (const item of QUALITY_PATTERNS) {
        if (item.re.test(input) && !tags.includes(item.tag)) {
            tags.push(item.tag);
        }
    }
    return tags;
}

const RELEASE_TECH_CUT_RE =
    /(?:^|[\s._\-\[(])(?:2160p|1080p|720p|480p|4k|uhd|fhd|full[\s._-]*hd|web[\s._-]*dl|web[\s._-]*rip|blu[\s._-]*ray|bd[\s._-]*remux|bdrip|remux|dvdrip|hdtv|amzn|dsnp|nf|cr|hmax|atvp|pmtp|pcok|hevc|x265|x264|h\.?264|h\.?265|avc|av1|ddp\d\.\d|dd\d\.\d|eac3|ac3|dts|aac|flac|atmos|truehd|10[\s._-]*bits?|dual(?:[\s._-]*audio)?|dublado|legendado|pt[\s._-]*br|hdr10?|repack|proper|multi)\b/i;

function parseMediaName(rawName) {
    const original = String(rawName || "");
    const ext = extOf(original);
    const hasKnownExt = VIDEO_EXTS.has(ext) || SUB_EXTS.has(ext);
    let stem = hasKnownExt ? stemOf(original) : original;

    const { override, cleaned } = extractExplicitOverride(stem);
    stem = cleaned.replace(/[\[(][0-9a-fA-F]{8}[\])]/g, " ");

    const hadFansubPrefix = /^\s*\[[^\]]{2,40}\][\s._-]*/.test(stem);
    const qualityTags = extractQualityTags(stem);

    let season = null;
    let episode = null;
    let isEpisodic = false;

    const sxe = stem.match(/(?:^|[\s._\-\[(])S(\d{1,2})[\s._-]*E(\d{1,4})(?:v\d)?(?=[\s._\-\])(]|$)/i);
    const xep = !sxe ? stem.match(/(?:^|[\s._\-\[(])(\d{1,2})x(\d{1,4})(?=[\s._\-\])(]|$)/i) : null;
    const animeEp = !sxe && !xep
        ? stem.match(/\s+[-–—]\s*0*(\d{1,4})(?:v\d)?(?:\s*(?:[\[(]|$)|[\s._-]+(?:1080p|720p|480p|2160p|4k|web|bluray|bd|hdtv|hevc|x264|x265|dual|dub|leg)\b)/i)
        : null;
    const seasonWord = !sxe && !xep && !animeEp
        ? stem.match(/(?:^|[\s._\-\[(])(?:(\d{1,2})(?:st|nd|rd|th)\s+season|(?:temporada|season|temp\.?)[\s._-]*0*(\d{1,2}))(?=[\s._\-\])(]|$)/i)
        : null;
    const seasonOnly = !sxe && !xep && !animeEp && !seasonWord
        ? stem.match(/(?:^|[\s._\-\[(])S0*(\d{1,2})(?=[\s._\-\])(]|$)/i)
        : null;

    if (sxe) {
        season = Number.parseInt(sxe[1], 10);
        episode = Number.parseInt(sxe[2], 10);
        isEpisodic = true;
        stem = stem.slice(0, sxe.index);
    } else if (xep && xep.index > 0) {
        season = Number.parseInt(xep[1], 10);
        episode = Number.parseInt(xep[2], 10);
        isEpisodic = true;
        stem = stem.slice(0, xep.index);
    } else if (animeEp) {
        const epNum = Number.parseInt(animeEp[1], 10);
        if (epNum >= 1 && (epNum < 1900 || epNum > 2099)) {
            episode = epNum;
            isEpisodic = true;
            stem = stem.slice(0, animeEp.index);
        }
    } else if (seasonWord && seasonWord.index > 0) {
        season = Number.parseInt(seasonWord[1] || seasonWord[2], 10);
        isEpisodic = true;
        stem = stem.slice(0, seasonWord.index);
    } else if (seasonOnly && seasonOnly.index > 0) {
        season = Number.parseInt(seasonOnly[1], 10);
        isEpisodic = true;
        stem = stem.slice(0, seasonOnly.index);
    }

    // Extract year (1920..2035) and truncate trailing release metadata at/after the year.
    let year = null;
    const parenYear = stem.match(/[\[(](19\d{2}|20[0-3]\d)[\])]/);
    if (parenYear && parenYear.index !== undefined) {
        const y = Number.parseInt(parenYear[1], 10);
        if (y >= 1920 && y <= 2035) {
            year = y;
            const before = stem.slice(0, parenYear.index).trim();
            const after = stem.slice(parenYear.index + parenYear[0].length).trim();
            stem = before || after;
        }
    } else {
        const techBeforeYear = stem.match(RELEASE_TECH_CUT_RE);
        const searchSlice = techBeforeYear && techBeforeYear.index > 0
            ? stem.slice(0, techBeforeYear.index)
            : stem;
        const yearRe = /(?:^|[\s._-])(19\d{2}|20[0-3]\d)(?=[\s._\-\[(]|$)/g;
        let chosen = null;
        let ym;
        while ((ym = yearRe.exec(searchSlice)) !== null) {
            if (ym.index <= 0) continue;
            const y = Number.parseInt(ym[1], 10);
            if (y < 1920 || y > 2035) continue;
            chosen = { index: ym.index, year: y };
        }
        if (chosen) {
            year = chosen.year;
            stem = stem.slice(0, chosen.index);
        }
    }

    // Truncate at first remaining streaming/quality/codec token (when title precedes it).
    const techCut = stem.match(RELEASE_TECH_CUT_RE);
    if (techCut && techCut.index > 0) {
        stem = stem.slice(0, techCut.index);
    }

    stem = stem.replace(/\[[^\]]*\]|\([^)]*\)|\{[^}]*\}/g, " ");
    stem = stem.replace(/[._]+/g, " ").replace(/[\s\-–—]+$/g, "").replace(/\s+/g, " ").trim();

    let categoryHint = "filmes";
    if (override) {
        categoryHint = override.provider === "anilist"
            ? "animes"
            : override.mediaType === "tv"
              ? "series"
              : "filmes";
    } else if (hadFansubPrefix && !sxe && !xep) {
        categoryHint = "animes";
    } else if (isEpisodic) {
        categoryHint = "series";
    }

    return {
        rawName: original,
        cleanTitle: stem || original.trim(),
        year,
        season,
        episode,
        isEpisodic,
        qualityTags,
        categoryHint,
        explicitOverride: override,
    };
}

function parseDirectQuery(query, activeCat) {
    const trimmed = String(query || "").trim();
    if (!trimmed) return null;

    let m = trimmed.match(/themoviedb\.org\/(movie|tv)\/(\d+)/i);
    if (m) return { provider: "tmdb", mediaType: m[1].toLowerCase(), id: m[2] };

    m = trimmed.match(/^\[?\s*tmdb[\s:_-]+(movie|tv)[\s:_-]+(\d+)\s*\]?$/i);
    if (m) return { provider: "tmdb", mediaType: m[1].toLowerCase(), id: m[2] };

    m = trimmed.match(/anilist\.co\/anime\/(\d+)/i);
    if (m) return { provider: "anilist", mediaType: "anime", id: m[1] };

    m = trimmed.match(/^\[?\s*anilist[\s:_-]+(\d+)\s*\]?$/i);
    if (m) return { provider: "anilist", mediaType: "anime", id: m[1] };

    if (/^\d{1,10}$/.test(trimmed)) {
        return { provider: activeCat.provider, mediaType: activeCat.mediaType, id: trimmed };
    }
    return null;
}

function stripTrailingTag(folderName) {
    const m = String(folderName || "").trim().match(TRAILING_TAG_RE);
    const body = m ? m[1] : String(folderName || "").trim();
    return body.replace(/\s*\((19\d{2}|20[0-3]\d)\)\s*$/, "").trim();
}

function extractFolderYear(folderName) {
    const m = String(folderName || "").match(/\((19\d{2}|20[0-3]\d)\)(?:\s*\[[^\]]+\])?\s*$/);
    return m ? Number.parseInt(m[1], 10) : null;
}

function buildRenames(selectedEntries, folderName, seasonNum, isEpisodic, keepOriginal) {
    if (keepOriginal) return null;
    const baseTitle = stripTrailingTag(folderName) || "Midia";
    const year = extractFolderYear(folderName);
    const renames = Object.create(null);
    const usedNames = new Set();
    for (const d of selectedEntries) {
        if (d.isDir && d.name) usedNames.add(String(d.name).toLowerCase());
    }
    const videoStemMap = Object.create(null);

    const files = selectedEntries.filter((e) => !e.isDir);
    const ordered = [
        ...files.filter((e) => isVideoName(e.name)),
        ...files.filter((e) => !isVideoName(e.name)),
    ];

    for (const entry of ordered) {
        const ext = extOf(entry.name);
        const dotExt = ext ? `.${ext}` : "";
        const origStem = stemOf(entry.name);
        const parsed = parseMediaName(entry.name);
        const tagsPart = parsed.qualityTags.length > 0 ? ` [${parsed.qualityTags.slice(0, 4).join(" ")}]` : "";

        let stem = "";
        if (isSubName(entry.name) && Object.hasOwn(videoStemMap, origStem.toLowerCase())) {
            stem = videoStemMap[origStem.toLowerCase()];
        } else if (isEpisodic && parsed.episode != null) {
            const sNum = parsed.season != null ? parsed.season : seasonNum || 1;
            stem = `${baseTitle} - S${pad2(sNum)}E${pad2(parsed.episode)}${tagsPart}`;
        } else if (year) {
            stem = `${baseTitle} (${year})${tagsPart}`;
        } else {
            stem = `${baseTitle}${tagsPart}`;
        }

        const maxStem = Math.max(12, MAX_SEGMENT_LEN - dotExt.length);
        let cleanStem = sanitizeSegment(stem, maxStem) || "Midia";
        let candidate = `${cleanStem}${dotExt}`;
        let counter = 2;
        while (usedNames.has(candidate.toLowerCase())) {
            const suffix = ` (${counter++})`;
            const trimmedStem = sanitizeSegment(cleanStem, Math.max(8, maxStem - suffix.length)) || "Midia";
            candidate = `${trimmedStem}${suffix}${dotExt}`;
        }
        usedNames.add(candidate.toLowerCase());
        if (isVideoName(entry.name)) {
            videoStemMap[origStem.toLowerCase()] = candidate.slice(0, candidate.length - dotExt.length);
        }
        if (candidate !== entry.name) {
            renames[entry.fullPath] = candidate;
        }
    }
    return renames;
}

function readStorage(key, fallback) {
    if (!oe.storage || typeof oe.storage.get !== "function") return fallback;
    try {
        const v = oe.storage.get(key);
        return v === undefined || v === null ? fallback : v;
    } catch (_) {
        return fallback;
    }
}

function writeStorage(key, value) {
    if (!oe.storage || typeof oe.storage.set !== "function") return false;
    try {
        oe.storage.set(key, value);
        return true;
    } catch (_) {
        return false;
    }
}

function utf8ByteLen(str) {
    let bytes = 0;
    for (let i = 0; i < str.length; i++) {
        const code = str.charCodeAt(i);
        if (code < 0x80) bytes += 1;
        else if (code < 0x800) bytes += 2;
        else if (code >= 0xD800 && code <= 0xDBFF) {
            bytes += 4;
            i++;
        } else {
            bytes += 3;
        }
    }
    return bytes;
}

function readDriveRoots() {
    const raw = readStorage("driveRoots", null);
    const out = Object.create(null);
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return out;
    for (const c of CATEGORIES) {
        const item = raw[c.id];
        if (item && typeof item === "object" && typeof item.token === "string" && item.token.trim()) {
            out[c.id] = {
                token: item.token.trim(),
                label: typeof item.label === "string" ? item.label : item.token.trim(),
                shortLabel: typeof item.shortLabel === "string" ? item.shortLabel : (item.label || item.token.trim()),
            };
        }
    }
    return out;
}

function readPrefs() {
    const raw = readStorage("prefs", null);
    const cat = raw && typeof raw.category === "string" && CATEGORIES.some((c) => c.id === raw.category)
        ? raw.category
        : "filmes";
    const keepOriginal = raw && typeof raw.keepOriginal === "boolean" ? raw.keepOriginal : true;
    return { category: cat, keepOriginal };
}

function readSearchCache() {
    const raw = readStorage("searchCache", null);
    const out = Object.create(null);
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return out;
    for (const k of Object.keys(raw)) {
        const v = raw[k];
        if (v && typeof v === "object" && Array.isArray(v.results)) {
            out[k] = v;
        }
    }
    return out;
}

function writeSearchCache(cacheObj) {
    const keys = Object.keys(cacheObj);
    let totalBytes = utf8ByteLen(JSON.stringify(cacheObj));
    if (keys.length > MAX_CACHE_ENTRIES || totalBytes > MAX_CACHE_UTF8_BYTES) {
        const sized = keys.map((k) => ({
            k,
            t: Number(cacheObj[k] && cacheObj[k].t) || 0,
            b: utf8ByteLen(JSON.stringify(k) + ":" + JSON.stringify(cacheObj[k])) + 1,
        }));
        sized.sort((a, b) => a.t - b.t);
        let remaining = keys.length;
        for (const item of sized) {
            if (remaining <= MAX_CACHE_ENTRIES && totalBytes <= MAX_CACHE_UTF8_BYTES) break;
            delete cacheObj[item.k];
            remaining--;
            totalBytes -= item.b;
        }
    }
    writeStorage("searchCache", cacheObj);
}

function getTmdbKey() {
    if (!oe.settings || typeof oe.settings.get !== "function") return "";
    const v = oe.settings.get("tmdbApiKey");
    return typeof v === "string" ? v.trim() : "";
}

function isTmdbBearer(key) {
    return key.startsWith("eyJ") || (key.length > 45 && key.includes("."));
}

function isPermError(err, kind) {
    const msg = String(err && err.message ? err.message : err);
    return msg.includes(`permission required: ${kind}`);
}

function errMsg(err) {
    return String(err && err.message ? err.message : err);
}

function mapTmdbItem(item, mediaType) {
    if (!item || item.id == null) return null;
    const isTv = mediaType === "tv";
    const title = String((isTv ? item.name : item.title) || (isTv ? item.original_name : item.original_title) || "").trim();
    const originalTitle = String((isTv ? item.original_name : item.original_title) || "").trim();
    const dateStr = String((isTv ? item.first_air_date : item.release_date) || "");
    const yearMatch = dateStr.match(/^(\d{4})/);
    const posterPath = typeof item.poster_path === "string"
        && /^\/[A-Za-z0-9_.-]+$/.test(item.poster_path)
        && item.poster_path !== "/."
        && !item.poster_path.includes("..")
        ? item.poster_path
        : null;
    const vote = typeof item.vote_average === "number" && item.vote_average > 0 ? item.vote_average : null;
    return {
        id: String(item.id),
        provider: "tmdb",
        mediaType,
        title: title || `TMDB ${item.id}`,
        originalTitle: originalTitle && originalTitle !== title ? originalTitle : "",
        year: yearMatch ? Number.parseInt(yearMatch[1], 10) : null,
        rating: vote ? Math.round(vote * 10) / 10 : null,
        posterUrl: posterPath ? `https://image.tmdb.org/t/p/w342${posterPath}` : null,
    };
}

function mapAniListItem(item) {
    if (!item || item.id == null) return null;
    const t = item.title || {};
    const title = String(t.romaji || t.english || t.native || `AniList ${item.id}`).trim();
    const alt = String(t.english && t.english !== title ? t.english : (t.native && t.native !== title ? t.native : "")).trim();
    const year = item.seasonYear || (item.startDate && item.startDate.year) || null;
    const score = typeof item.averageScore === "number" && item.averageScore > 0 ? Math.round((item.averageScore / 10) * 10) / 10 : null;
    const cover = item.coverImage || {};
    const rawPoster = cover.large || cover.medium || "";
    const posterUrl = typeof rawPoster === "string" && rawPoster.startsWith("https://s4.anilist.co/") ? rawPoster : null;
    return {
        id: String(item.id),
        provider: "anilist",
        mediaType: "anime",
        title,
        originalTitle: alt,
        year: year && Number.isFinite(Number(year)) ? Number(year) : null,
        rating: score,
        posterUrl,
    };
}

function sortByYearBoost(results, targetYear) {
    if (!targetYear) return results;
    return [...results].sort((a, b) => {
        const aExact = a.year === targetYear ? 1 : 0;
        const bExact = b.year === targetYear ? 1 : 0;
        return bExact - aExact;
    });
}

async function fetchTmdb(query, mediaType, targetYear, directId) {
    const key = getTmdbKey();
    if (!key) {
        return { missingKey: true, results: [] };
    }
    const bearer = isTmdbBearer(key);
    const headers = bearer
        ? { Authorization: `Bearer ${key}`, Accept: "application/json" }
        : { Accept: "application/json" };
    const authQs = bearer ? "" : `&api_key=${encodeURIComponent(key)}`;
    const url = directId
        ? `https://api.themoviedb.org/3/${mediaType}/${encodeURIComponent(directId)}?language=pt-BR${authQs}`
        : `https://api.themoviedb.org/3/search/${mediaType}?query=${encodeURIComponent(query)}&language=pt-BR&include_adult=false${authQs}`;

    let resp;
    try {
        resp = await oe.fetch(url, { headers });
    } catch (err) {
        let msg = errMsg(err);
        if (key) {
            msg = msg.split(encodeURIComponent(key)).join("[secret]").split(key).join("[secret]");
        }
        throw new Error(msg);
    }
    if (!resp) throw new Error("Sem resposta do TMDB");
    if (resp.status === 401 || resp.status === 403) {
        throw new Error("Chave do TMDB inválida ou sem acesso. Verifique em Opções › Plugins › Media Organizer.");
    }
    if (resp.status === 404 && directId) {
        return { missingKey: false, results: [] };
    }
    if (!resp.ok) {
        throw new Error(`Erro ao consultar o TMDB (HTTP ${resp.status}).`);
    }
    let data = null;
    try {
        data = JSON.parse(resp.text || "{}");
    } catch (_) {
        throw new Error("Resposta inválida do TMDB.");
    }
    if (directId) {
        const hit = mapTmdbItem(data, mediaType);
        return { missingKey: false, results: hit ? [hit] : [] };
    }
    const rawList = Array.isArray(data.results) ? data.results : [];
    const mapped = rawList.map((it) => mapTmdbItem(it, mediaType)).filter(Boolean);
    return { missingKey: false, results: sortByYearBoost(mapped, targetYear).slice(0, MAX_MATCHES) };
}

async function fetchAniList(query, targetYear, directId) {
    const gql = directId
        ? `query ById($id: Int!) { Media(id: $id, type: ANIME) { id title { romaji english native } seasonYear startDate { year } format episodes averageScore coverImage { large medium } } }`
        : `query SearchAnime($search: String!) { Page(page: 1, perPage: ${MAX_MATCHES}) { media(search: $search, type: ANIME, sort: [SEARCH_MATCH, POPULARITY_DESC]) { id title { romaji english native } seasonYear startDate { year } format episodes averageScore coverImage { large medium } } } }`;
    const variables = directId ? { id: Number.parseInt(directId, 10) } : { search: query };
    const resp = await oe.fetch("https://graphql.anilist.co", {
        method: "POST",
        headers: { "Content-Type": "application/json", Accept: "application/json" },
        body: JSON.stringify({ query: gql, variables }),
    });
    if (!resp) throw new Error("Sem resposta do AniList");
    if (resp.status === 429) {
        throw new Error("Limite temporário do AniList atingido (HTTP 429). Tente novamente em instantes.");
    }
    if (!resp.ok && !(resp.status === 404 && directId)) {
        throw new Error(`Erro ao consultar o AniList (HTTP ${resp.status}).`);
    }
    let json = null;
    try {
        json = JSON.parse(resp.text || "{}");
    } catch (_) {
        throw new Error("Resposta inválida do AniList.");
    }
    if (directId) {
        const hit = json.data && json.data.Media ? mapAniListItem(json.data.Media) : null;
        return { missingKey: false, results: hit ? [hit] : [] };
    }
    const media = json.data && json.data.Page && Array.isArray(json.data.Page.media)
        ? json.data.Page.media
        : [];
    const mapped = media.map(mapAniListItem).filter(Boolean);
    return { missingKey: false, results: sortByYearBoost(mapped, targetYear).slice(0, MAX_MATCHES) };
}

// Persistent plugin state across renders.
const BATCH_CONCURRENCY = 3;
const prefs = readPrefs();
let driveRoots = readDriveRoots();
let searchCache = readSearchCache();
let cacheSeq = Object.values(searchCache).reduce((m, v) => Math.max(m, Number(v && v.t) || 0), 0);

let activeFolder = "";
let activeListingVer = -1;
let works = [];
let focusedWorkId = "";
let needsInitialFocus = false;
let loadingFolder = false;
let loadReqSeq = 0;
let batchRunning = false;
let batchActive = 0;
let batchQueue = [];
let batchReqSeq = 0;

let showRootsPanel = rootCount() === 0;
let keepOriginal = prefs.keepOriginal;
let pickingRoot = false;
let transferring = false;
let statusBanner = null; // { kind: "info" | "warn" | "error" | "ok", text }

function setStatus(kind, text) {
    statusBanner = text ? { kind, text } : null;
}

function savePrefs(lastCatId) {
    writeStorage("prefs", { category: lastCatId || prefs.category || "filmes", keepOriginal });
}

function rootCount() {
    let n = 0;
    for (const c of CATEGORIES) {
        if (driveRoots[c.id]) n++;
    }
    return n;
}

function cacheKeyFor(provider, mediaType, q, year) {
    const y = year != null && year !== "" ? `:${year}` : "";
    return `${provider}:${mediaType}:${normQuery(q)}${y}`;
}

function lookupLegacyCache(provider, mediaType, q, year) {
    if (year == null || year === "") return null;
    const legacyKey = cacheKeyFor(provider, mediaType, q, null);
    if (!Object.hasOwn(searchCache, legacyKey)) return null;
    const results = searchCache[legacyKey].results;
    if (!Array.isArray(results) || !results.some((r) => Number(r && r.year) === Number(year))) {
        return null;
    }
    return results;
}

function lookupCache(provider, mediaType, q, year) {
    const key = cacheKeyFor(provider, mediaType, q, year);
    if (Object.hasOwn(searchCache, key)) {
        return sortByYearBoost(searchCache[key].results, year);
    }
    const legacy = lookupLegacyCache(provider, mediaType, q, year);
    return legacy ? sortByYearBoost(legacy, year) : null;
}

function activeEntriesOf(work) {
    if (!work) return [];
    return work.entries.filter((e) => !work.excludedPaths.has(e.fullPath));
}

function getFocusedWork() {
    return works.find((w) => w.id === focusedWorkId) || works[0] || null;
}

function checkedWorks() {
    return works.filter((w) => w.checked && activeEntriesOf(w).length > 0);
}

function isWorkMatched(work) {
    if (!work) return false;
    const clean = sanitizeSegment(work.folderName, MAX_SEGMENT_LEN);
    if (!clean) return false;
    return Boolean(work.selectedMatchKey) || TRAILING_TAG_RE.test(clean);
}

function isWorkReady(work) {
    if (!work || work.searching) return false;
    if (activeEntriesOf(work).length === 0) return false;
    const root = driveRoots[work.category];
    if (!root || !root.token) return false;
    return isWorkMatched(work);
}

function workStatus(work) {
    if (work.searching) return { id: "loading", label: "Buscando", tone: "blue" };
    if (activeEntriesOf(work).length === 0) return { id: "empty", label: "Sem arq.", tone: "neutral" };
    if (isWorkMatched(work)) {
        const root = driveRoots[work.category];
        if (!root || !root.token) return { id: "noroot", label: "Sem pasta", tone: "orange" };
        return { id: "ready", label: "Pronto", tone: "green" };
    }
    if (work.searchAttempted) return { id: "review", label: "Revisar", tone: "orange" };
    return { id: "idle", label: "Pendente", tone: "neutral" };
}

function workTagOf(work) {
    if (!work) return "";
    const clean = sanitizeSegment(work.folderName, MAX_SEGMENT_LEN);
    const m = clean.match(TRAILING_TAG_RE);
    return m ? m[2] : "";
}

function cancelWorkSearch(work) {
    if (!work) return;
    work.searchReqSeq++;
    work.searching = false;
}

function cancelBatch() {
    batchReqSeq++;
    batchQueue = [];
    batchActive = 0;
    batchRunning = false;
    for (const w of works) cancelWorkSearch(w);
}

function selectMatchForWork(work, match) {
    if (!work || !match) return;
    work.selectedMatchKey = `${match.provider}:${match.mediaType}:${match.id}`;
    work.folderName = buildFolderName(match);
    work.errorText = "";
}

function buildWorkKey(entry, parsed) {
    if (!entry.isDir && !isMediaFile(entry.name)) {
        return `file::${entry.name.toLowerCase()}`;
    }
    const base = normQuery(parsed.cleanTitle || entry.name);
    if (parsed.isEpisodic) {
        const seasonPart = parsed.season != null ? `s${pad2(parsed.season)}` : "ep";
        return `ep::${base}::${seasonPart}`;
    }
    const yearPart = parsed.year != null ? `y${parsed.year}` : "m";
    return `mv::${base}::${yearPart}`;
}

function createWorkFromGroup(key, groupEntries) {
    const primary = groupEntries.find((e) => !e.isDir && isVideoName(e.name)) || groupEntries[0];
    const p = parseMediaName(primary.name);
    const catId = p.categoryHint && CATEGORIES.some((c) => c.id === p.categoryHint) ? p.categoryHint : "filmes";
    const catObj = categoryById(catId);
    const seasonHint = p.season && p.season > 0 ? p.season : 1;
    let query = p.cleanTitle;
    let cacheQ = p.cleanTitle;
    if (p.explicitOverride) {
        const ov = p.explicitOverride;
        const ovTag = ov.provider === "anilist" ? "anilist" : `tmdb-${ov.mediaType}`;
        query = `${ovTag}-${ov.id}`;
        cacheQ = ov.id;
    }
    const work = {
        id: key,
        displayTitle: p.cleanTitle || primary.name,
        entries: groupEntries,
        excludedPaths: new Set(),
        checked: false,
        filesExpanded: false,
        category: catId,
        useSeason: catObj.defaultSeason,
        seasonText: seasonLabel(seasonHint),
        parsedYearHint: p.year,
        parsedSeasonHint: seasonHint,
        searchQuery: query,
        searchResults: [],
        searchAttempted: false,
        searching: false,
        searchReqSeq: 0,
        selectedMatchKey: "",
        folderName: sanitizeSegment(p.cleanTitle + (p.year ? ` (${p.year})` : ""), MAX_SEGMENT_LEN),
        errorText: "",
    };
    const cached = lookupCache(catObj.provider, catObj.mediaType, cacheQ, p.year);
    if (cached && cached.length > 0) {
        work.searchResults = cached.slice(0, MAX_MATCHES);
        work.searchAttempted = true;
        selectMatchForWork(work, work.searchResults[0]);
    }
    return work;
}

function buildWorksFromEntries(list, prevWorks) {
    const prevById = new Map();
    for (const pw of prevWorks || []) prevById.set(pw.id, pw);

    const groups = new Map();
    const order = [];
    for (const entry of list) {
        const parsed = parseMediaName(entry.name);
        const key = buildWorkKey(entry, parsed);
        if (!groups.has(key)) {
            groups.set(key, []);
            order.push(key);
        }
        groups.get(key).push(entry);
    }

    const survivingIds = new Set(order);
    for (const pw of prevWorks || []) {
        if (!survivingIds.has(pw.id)) {
            cancelWorkSearch(pw);
        }
    }

    return order.map((key) => {
        const gEntries = groups.get(key);
        const prev = prevById.get(key);
        if (!prev) return createWorkFromGroup(key, gEntries);
        const validPaths = new Set(gEntries.map((e) => e.fullPath));
        const keptExcluded = new Set();
        for (const ex of prev.excludedPaths) {
            if (validPaths.has(ex)) keptExcluded.add(ex);
        }
        prev.entries = gEntries;
        prev.excludedPaths = keptExcluded;
        return prev;
    });
}

function runSearchForWork(work, overrideQuery, opts) {
    if (!work) return Promise.resolve();
    const o = opts || {};
    cancelWorkSearch(work);
    const q = String(overrideQuery !== undefined ? overrideQuery : work.searchQuery).trim();
    work.searchQuery = q;
    if (!q) {
        work.searchResults = [];
        work.searchAttempted = false;
        if (!o.silent) setStatus("info", "Digite o nome do filme, série ou anime para buscar.");
        return Promise.resolve();
    }
    const catObj = categoryById(work.category);
    const direct = parseDirectQuery(q, catObj);
    const effectiveProvider = direct ? direct.provider : catObj.provider;
    const effectiveType = direct ? direct.mediaType : catObj.mediaType;
    const yearKey = direct ? null : work.parsedYearHint;
    const cKey = cacheKeyFor(effectiveProvider, effectiveType, direct ? `${direct.id}` : q, yearKey);
    const cachedRaw = Object.hasOwn(searchCache, cKey)
        ? searchCache[cKey].results
        : lookupLegacyCache(effectiveProvider, effectiveType, q, yearKey);

    if (cachedRaw) {
        const hits = sortByYearBoost(cachedRaw, yearKey).slice(0, MAX_MATCHES);
        work.searchResults = hits;
        work.searchAttempted = true;
        work.searching = false;
        work.errorText = "";
        if (hits.length > 0) selectMatchForWork(work, hits[0]);
        if (!o.silent) setStatus(null, "");
        return Promise.resolve();
    }

    if (effectiveProvider === "tmdb" && !getTmdbKey()) {
        work.searchResults = [];
        work.searchAttempted = true;
        work.searching = false;
        work.selectedMatchKey = "";
        if (!o.silentMissingKey) {
            setStatus(
                "warn",
                "Configure sua chave do TMDB em Opções › Plugins › Media Organizer. Para Animes (AniList) não é preciso chave.",
            );
        }
        return Promise.resolve();
    }

    const reqId = ++work.searchReqSeq;
    const reqFolder = activeFolder;
    work.searching = true;
    work.searchAttempted = true;
    work.errorText = "";
    if (!o.silent) setStatus(null, "");

    return (async () => {
        try {
            const res = effectiveProvider === "anilist"
                ? await fetchAniList(q, work.parsedYearHint, direct ? direct.id : null)
                : await fetchTmdb(q, effectiveType, work.parsedYearHint, direct ? direct.id : null);
            if (reqId !== work.searchReqSeq || reqFolder !== activeFolder || !works.includes(work)) return;
            work.searching = false;
            if (res.missingKey) {
                if (!o.silentMissingKey) {
                    setStatus("warn", "Configure sua chave do TMDB em Opções › Plugins › Media Organizer.");
                }
                return;
            }
            work.searchResults = res.results;
            if (res.results.length > 0) {
                searchCache[cKey] = { t: ++cacheSeq, results: res.results };
                writeSearchCache(searchCache);
                selectMatchForWork(work, res.results[0]);
            } else {
                work.selectedMatchKey = "";
            }
        } catch (err) {
            if (reqId !== work.searchReqSeq || reqFolder !== activeFolder || !works.includes(work)) return;
            work.searching = false;
            const msg = errMsg(err);
            work.errorText = msg;
            if (!o.silent) {
                if (isPermError(err, "network")) {
                    setStatus(
                        "warn",
                        "Permissão de rede necessária. Ative em Opções › Plugins › Media Organizer › Permissões.",
                    );
                } else {
                    setStatus("error", msg);
                }
            }
        }
    })();
}

function batchTargets() {
    const selectedPending = works.filter((w) => w.checked && !isWorkMatched(w) && !w.searching && activeEntriesOf(w).length > 0);
    if (selectedPending.length > 0) return { mode: "selected", list: selectedPending };
    const remaining = works.filter((w) => !isWorkMatched(w) && !w.searching && activeEntriesOf(w).length > 0);
    return { mode: "remaining", list: remaining };
}

function identifyBatch() {
    if (batchRunning) return;
    const { list } = batchTargets();
    if (list.length === 0) {
        setStatus("ok", "Todas as obras já estão identificadas.");
        return;
    }

    const needsTmdb = list.some((w) => {
        const catObj = categoryById(w.category);
        const direct = parseDirectQuery(w.searchQuery, catObj);
        return (direct ? direct.provider : catObj.provider) === "tmdb";
    });
    const missingKey = needsTmdb && !getTmdbKey();
    if (missingKey) {
        setStatus(
            "warn",
            "Configure sua chave do TMDB em Opções › Plugins › Media Organizer. Para Animes (AniList) não é preciso chave.",
        );
    } else {
        setStatus(null, "");
    }

    const runToken = ++batchReqSeq;
    const reqFolder = activeFolder;
    batchRunning = true;
    batchQueue = list.slice();
    batchActive = 0;

    function finishBatch() {
        batchRunning = false;
        const liveList = list.filter((it) => works.includes(it));
        if (!missingKey && liveList.length > 0) {
            const okCount = liveList.filter((it) => isWorkMatched(it)).length;
            const revCount = liveList.length - okCount;
            if (revCount === 0) {
                setStatus("ok", `${okCount} ${okCount === 1 ? "obra identificada" : "obras identificadas"} com sucesso.`);
            } else {
                setStatus("info", `${okCount} pronta(s), ${revCount} precisando de revisão.`);
            }
        }
    }

    function pump() {
        if (runToken !== batchReqSeq || reqFolder !== activeFolder) return;
        while (batchActive < BATCH_CONCURRENCY && batchQueue.length > 0) {
            const w = batchQueue.shift();
            if (!w || !works.includes(w) || isWorkMatched(w) || w.searching) continue;
            batchActive++;
            task.spawn(async () => {
                try {
                    await runSearchForWork(w, w.searchQuery, { silent: true, silentMissingKey: true });
                } finally {
                    if (runToken === batchReqSeq && reqFolder === activeFolder) {
                        batchActive = Math.max(0, batchActive - 1);
                        if (batchQueue.length > 0) {
                            pump();
                        } else if (batchActive === 0) {
                            finishBatch();
                        }
                    }
                }
            });
        }
        if (batchActive === 0 && batchQueue.length === 0) {
            finishBatch();
        }
    }
    pump();
}

function loadFolder(folder, listingVer, force) {
    if (!force && folder === activeFolder && listingVer === activeListingVer) return;
    const isNewFolder = folder !== activeFolder;
    activeFolder = folder;
    activeListingVer = listingVer;
    loadingFolder = true;
    if (isNewFolder) {
        cancelBatch();
        works = [];
        focusedWorkId = "";
        needsInitialFocus = true;
        statusBanner = null;
    }
    const reqId = ++loadReqSeq;
    const reqFolder = folder;
    task.spawn(async () => {
        try {
            const raw = await oe.list(reqFolder);
            if (reqId !== loadReqSeq || reqFolder !== activeFolder) return;
            const list = raw
                .map((e) => ({
                    name: e.name,
                    fullPath: joinPath(reqFolder, e.name),
                    isDir: Boolean(e.isDir),
                    size: Number(e.size) || 0,
                }))
                .sort((a, b) => {
                    const rank = (x) => (isVideoName(x.name) ? 0 : isSubName(x.name) ? 1 : x.isDir ? 2 : 3);
                    const ra = rank(a);
                    const rb = rank(b);
                    if (ra !== rb) return ra - rb;
                    return a.name.localeCompare(b.name);
                });

            const prev = isNewFolder ? [] : works;
            works = buildWorksFromEntries(list, prev);
            loadingFolder = false;

            if (needsInitialFocus) {
                needsInitialFocus = false;
                const first = works[0] || null;
                if (first) {
                    first.checked = true;
                    focusedWorkId = first.id;
                    if (!isWorkMatched(first)) {
                        const catObj = categoryById(first.category);
                        if (first.searchQuery.trim() && (catObj.provider === "anilist" || Boolean(getTmdbKey()))) {
                            runSearchForWork(first, first.searchQuery, { silentMissingKey: true });
                        }
                    }
                }
            } else if (!works.some((w) => w.id === focusedWorkId)) {
                focusedWorkId = works[0] ? works[0].id : "";
            }
        } catch (err) {
            if (reqId !== loadReqSeq || reqFolder !== activeFolder) return;
            loadingFolder = false;
            setStatus("error", errMsg(err));
        }
    });
}

function pickCategoryRoot(catId) {
    if (pickingRoot) return;
    pickingRoot = true;
    const catObj = categoryById(catId);
    const existing = driveRoots[catId];
    setStatus(null, "");
    task.spawn(async () => {
        try {
            const opts = { title: `Escolher pasta de ${catObj.label} no Google Drive` };
            if (existing && existing.token) opts.initial = existing.token;
            const res = await oe.pickFolder(opts);
            if (!res || res.cancelled) return;
            driveRoots[catId] = {
                token: res.token,
                label: res.label || res.token,
                shortLabel: res.shortLabel || res.label || res.token,
            };
            if (writeStorage("driveRoots", driveRoots)) {
                setStatus("ok", `Pasta de ${catObj.label} salva: ${driveRoots[catId].shortLabel}`);
            } else {
                setStatus("warn", `Pasta de ${catObj.label} definida apenas nesta sessão (falha ao salvar no armazenamento do plugin).`);
            }
        } catch (err) {
            if (isPermError(err, "writeRemote")) {
                setStatus(
                    "warn",
                    "Permissão de envio para o Google Drive necessária. Ative em Opções › Plugins › Media Organizer › Permissões.",
                );
            } else {
                setStatus("error", errMsg(err));
            }
        } finally {
            pickingRoot = false;
        }
    });
}

function buildGroupPayload(work) {
    const catObj = categoryById(work.category);
    const root = driveRoots[catObj.id];
    const sel = activeEntriesOf(work);
    const cleanFolder = sanitizeSegment(work.folderName, MAX_SEGMENT_LEN);
    const cleanSeason = work.useSeason ? sanitizeSegment(work.seasonText, MAX_SEGMENT_LEN) : "";
    if (!root || !root.token || sel.length === 0 || !cleanFolder) return null;

    const fallbackSeason = seasonNumFromText(work.seasonText, work.parsedSeasonHint);
    const subfolders = cleanSeason ? [cleanFolder, cleanSeason] : [cleanFolder];
    const renames = buildRenames(
        sel,
        cleanFolder,
        fallbackSeason,
        work.useSeason || catObj.defaultSeason || catObj.id === "animes",
        keepOriginal,
    );
    const payload = {
        destination: root.token,
        sources: sel.map((e) => e.fullPath),
        subfolders,
    };
    if (renames && Object.keys(renames).length > 0) {
        payload.renames = renames;
    }
    return { catId: catObj.id, catLabel: catObj.label, token: root.token, count: sel.length, payload };
}

function transferableWorks() {
    const checked = checkedWorks();
    if (checked.length === 1) {
        const w = checked[0];
        const ok = !w.searching && Boolean(sanitizeSegment(w.folderName, MAX_SEGMENT_LEN)) && Boolean(driveRoots[w.category] && driveRoots[w.category].token);
        return { checked, ready: ok ? [w] : [] };
    }
    const ready = checked.filter(isWorkReady);
    return { checked, ready };
}

function triggerTransfer() {
    if (transferring) return;
    const { checked, ready } = transferableWorks();
    if (checked.length === 0) {
        setStatus("info", "Selecione pelo menos uma obra para mover.");
        return;
    }
    if (ready.length === 0) {
        const first = checked[0];
        const catObj = categoryById(first.category);
        if (!driveRoots[first.category] || !driveRoots[first.category].token) {
            setStatus("warn", `Escolha primeiro a pasta de ${catObj.label} no Google Drive.`);
        } else {
            setStatus("info", "Identifique as obras selecionadas antes de mover para o Google Drive.");
        }
        return;
    }

    const built = ready.map(buildGroupPayload).filter(Boolean);
    if (built.length === 0) return;

    const totalItems = built.reduce((sum, b) => sum + b.count, 0);
    const isSingle = built.length === 1;
    const req = isSingle
        ? { ...built[0].payload, mode: "move" }
        : { batches: built.map((b) => b.payload), mode: "move" };

    transferring = true;
    setStatus(null, "");
    task.spawn(async () => {
        try {
            const res = await oe.transfer(req);
            transferring = false;
            if (!res || res.cancelled) {
                setStatus("info", "Envio cancelado.");
            } else {
                const n = typeof res.queued === "number" && Number.isFinite(res.queued) ? res.queued : totalItems;
                if (n === 0) {
                    setStatus("info", "Os itens selecionados já estão na fila de envio.");
                } else if (isSingle) {
                    setStatus("ok", `${n} ${n === 1 ? "item adicionado" : "itens adicionados"} à fila de envio para o Google Drive.`);
                } else {
                    setStatus("ok", `${built.length} obras (${n} ${n === 1 ? "item" : "itens"}) adicionadas à fila de envio para o Google Drive.`);
                }
            }
        } catch (err) {
            transferring = false;
            const msg = errMsg(err);
            if (isPermError(err, "writeRemote")) {
                setStatus(
                    "warn",
                    "Permissão de envio para o Google Drive necessária. Ative em Opções › Plugins › Media Organizer › Permissões.",
                );
            } else if (msg.includes("invalid or unknown destination")) {
                if (isSingle) {
                    const b = built[0];
                    if (driveRoots[b.catId] && driveRoots[b.catId].token === b.token) {
                        delete driveRoots[b.catId];
                        writeStorage("driveRoots", driveRoots);
                        setStatus("warn", `A pasta salva de ${b.catLabel} não é mais válida. Escolha a pasta novamente no Google Drive.`);
                    } else {
                        setStatus("info", "O envio anterior usava uma pasta antiga e foi cancelado.");
                    }
                } else {
                    setStatus("warn", "Uma das pastas salvas no Google Drive não é mais válida. Verifique em Pastas no Drive.");
                }
            } else {
                setStatus("error", msg);
            }
        }
    });
}

function themeColors(dark) {
    return dark
        ? {
              page: "#1c1c1e",
              card: "#27272b",
              raised: "#2c2c31",
              line: "#333338",
              border: "#3f3f46",
              divider: "#34343a",
              text: "#f4f4f6",
              muted: "#a1a1aa",
              faint: "#787882",
              blue: "#0A84FF",
              blueBg: "#162d47",
              blueInk: "#4DA3FF",
              greenBg: "#153220",
              greenInk: "#4CD964",
              amberBg: "#3b280e",
              amberInk: "#FFB340",
              redBg: "#3c1a1b",
              redInk: "#FF6961",
              placeholder: "#313136",
          }
        : {
              page: "#fcfcfd",
              card: "#f1f1f3",
              raised: "#ffffff",
              line: "#e5e5ea",
              border: "#d8d8de",
              divider: "#e2e2e7",
              text: "#18181b",
              muted: "#63636c",
              faint: "#8e8e98",
              blue: "#007AFF",
              blueBg: "#e4f0ff",
              blueInk: "#0068DA",
              greenBg: "#e2f6e8",
              greenInk: "#1F8A3B",
              amberBg: "#fff0d8",
              amberInk: "#C93400",
              redBg: "#ffe6e4",
              redInk: "#D70015",
              placeholder: "#e5e5ea",
          };
}

function insetDivider(c) {
    return ui.row({ w: "full", px: 16 }, [
        ui.box({ w: "full", h: 1, fill: c.divider }),
    ]);
}

function renderRootsPanel(c) {
    const rows = [];
    for (let i = 0; i < CATEGORIES.length; i++) {
        const cat = CATEGORIES[i];
        const saved = driveRoots[cat.id];
        if (i > 0) rows.push(insetDivider(c));
        rows.push(
            ui.row(
                { key: `root-row-${cat.id}`, w: "full", px: 16, py: 9, gap: 10, align: "center" },
                [
                    ui.text(cat.label, { size: 12, weight: "medium", color: c.text, w: 74, noWrap: true }),
                    ui.text(saved ? saved.shortLabel : "Não configurada", {
                        size: 12,
                        color: saved ? c.greenInk : c.amberInk,
                        grow: 1,
                        minW: 0,
                        truncate: true,
                    }),
                    ui.button(saved ? "Trocar" : "Escolher", {
                        key: `pick-root-${cat.id}`,
                        variant: "neutral",
                        size: "sm",
                        onPress() { pickCategoryRoot(cat.id); },
                    }),
                ],
            ),
        );
    }
    return ui.col({ key: "roots-panel", w: "full", gap: 6 }, [
        ui.row({ w: "full", px: 2, gap: 8, align: "center" }, [
            ui.text("Pastas-raiz salvas por categoria", { size: 11, weight: "medium", color: c.muted, grow: 1 }),
            ui.badge("Token seguro", { tone: "green" }),
        ]),
        ui.col({ w: "full", radius: 10, fill: c.card, clip: true }, rows),
    ]);
}

function renderBanner(c) {
    if (!statusBanner || !statusBanner.text) return null;
    const cfg = statusBanner.kind === "error"
        ? { bg: c.redBg, fg: c.redInk, icon: "alert", tone: "red" }
        : statusBanner.kind === "warn"
          ? { bg: c.amberBg, fg: c.amberInk, icon: "warning", tone: "orange" }
          : statusBanner.kind === "ok"
            ? { bg: c.greenBg, fg: c.greenInk, icon: "check-circle", tone: "green" }
            : { bg: c.blueBg, fg: c.blueInk, icon: "info", tone: "blue" };
    return ui.row(
        { key: "status-banner", w: "full", px: 14, py: 9, gap: 9, radius: 10, fill: cfg.bg, align: "center" },
        [
            ui.icon({ name: cfg.icon, size: 15, tone: cfg.tone }),
            ui.text(statusBanner.text, { size: 12, color: cfg.fg, wrap: true, grow: 1, minW: 0 }),
        ],
    );
}

function renderWorksColumn(c) {
    const checkedCount = works.filter((w) => w.checked).length;
    const readyCheckedCount = checkedWorks().filter(isWorkReady).length;
    const totalCheckedBytes = checkedWorks().reduce(
        (sum, w) => sum + activeEntriesOf(w).reduce((s, e) => s + (e.size || 0), 0),
        0,
    );
    const { mode: batchMode, list: batchList } = batchTargets();
    const batchLabel = batchRunning
        ? "Identificando..."
        : batchList.length === 0
          ? "Todas identificadas"
          : batchMode === "selected"
            ? `Identificar selecionadas (${batchList.length})`
            : `Identificar restantes (${batchList.length})`;

    const rows = [];
    if (loadingFolder && works.length === 0) {
        rows.push(ui.row({ w: "full", px: 12, py: 18, gap: 8, justify: "center", align: "center" }, [
            ui.loader({ size: 14, tone: "blue" }),
            ui.text("Lendo pasta...", { size: 12, color: c.muted }),
        ]));
    } else if (works.length === 0) {
        rows.push(ui.row({ w: "full", px: 12, py: 18, justify: "center" }, [
            ui.text("Pasta vazia", { size: 12, color: c.muted }),
        ]));
    } else {
        for (let i = 0; i < works.length; i++) {
            const w = works[i];
            const focused = w.id === focusedWorkId;
            const active = activeEntriesOf(w);
            const sizeBytes = active.reduce((s, e) => s + (e.size || 0), 0);
            const metaText = w.entries.length === 1
                ? (w.entries[0].isDir ? "Pasta local" : `${extOf(w.entries[0].name).toUpperCase() || "ARQ"}${sizeBytes > 0 ? ` · ${formatBytes(sizeBytes)}` : ""}`)
                : `${active.length}/${w.entries.length} arq.${sizeBytes > 0 ? ` · ${formatBytes(sizeBytes)}` : ""}`;
            const st = workStatus(w);
            const tag = isWorkMatched(w) ? workTagOf(w) : "";

            const textChildren = [
                ui.text(w.displayTitle, { size: 12, weight: focused || w.checked ? "semibold" : "medium", color: c.text, truncate: true, maxLines: 1 }),
                ui.row({ w: "full", gap: 6, align: "center", justify: "between" }, [
                    ui.text(metaText, { size: 11, color: c.muted, noWrap: true, truncate: true }),
                    ui.badge(st.label, { tone: st.tone }),
                ]),
            ];
            if (tag) {
                textChildren.push(ui.text(tag, { size: 10, color: c.greenInk, noWrap: true, truncate: true }));
            }

            rows.push(
                ui.row(
                    {
                        key: `work-row-${i}`,
                        w: "full",
                        px: 8,
                        py: 7,
                        gap: 8,
                        radius: 8,
                        align: "start",
                        fill: focused ? c.blueBg : undefined,
                        border: focused ? c.blue : undefined,
                        borderWidth: focused ? 1 : 0,
                        hover: focused ? c.blueBg : "hover",
                    },
                    [
                        ui.row({ pt: 2 }, [
                            ui.checkbox({
                                key: `work-check-${i}`,
                                checked: w.checked,
                                label: w.displayTitle,
                                onToggle() { w.checked = !w.checked; },
                            }),
                        ]),
                        ui.col(
                            {
                                grow: 1,
                                minW: 0,
                                gap: 3,
                                cursor: "pointer",
                                onPress() { focusedWorkId = w.id; },
                            },
                            textChildren,
                        ),
                    ],
                ),
            );
        }
    }

    const summaryText = `${readyCheckedCount} ${readyCheckedCount === 1 ? "pronta" : "prontas"}${totalCheckedBytes > 0 ? ` · ${formatBytes(totalCheckedBytes)}` : ""}`;

    return ui.col({ key: "col-files", w: 226, minW: 204, grow: 1, gap: 8 }, [
        ui.row({ w: "full", px: 2, gap: 8, align: "center" }, [
            ui.text(`Obras (${checkedCount}/${works.length})`, {
                size: 12,
                weight: "semibold",
                color: c.text,
                grow: 1,
                noWrap: true,
            }),
            ui.text("Todas", {
                key: "sel-all",
                size: 11,
                weight: "medium",
                color: c.blueInk,
                cursor: "pointer",
                onPress() { for (const w of works) w.checked = true; },
            }),
            ui.text("·", { size: 11, color: c.faint }),
            ui.text("Limpar", {
                key: "sel-none",
                size: 11,
                color: c.muted,
                cursor: "pointer",
                onPress() { for (const w of works) w.checked = false; },
            }),
        ]),
        ui.button(batchLabel, {
            key: "btn-identify-batch",
            variant: "neutral",
            size: "sm",
            icon: "search",
            w: "full",
            disabled: batchRunning || batchList.length === 0,
            onPress: identifyBatch,
        }),
        ui.col({ w: "full", radius: 10, fill: c.card, pad: 4, gap: 3, clip: true }, rows),
        ui.row({ w: "full", px: 4 }, [
            ui.text(summaryText, { size: 11, color: c.faint, noWrap: true }),
        ]),
    ]);
}

function renderMatchCard(work, match, idx, c) {
    const keyId = `${match.provider}:${match.mediaType}:${match.id}`;
    const selected = work.selectedMatchKey === keyId;
    const tagPrefix = match.provider === "anilist" ? "AL" : "TMDB";

    const poster = match.posterUrl
        ? ui.image({ key: `poster-${match.provider}-${match.id}`, url: match.posterUrl, w: 48, h: 72, radius: 6 })
        : ui.col({ w: 48, h: 72, radius: 6, fill: c.placeholder, gap: 4, center: true }, [
              ui.icon({ name: "film", size: 18, tone: "faint" }),
              ui.text(tagPrefix, { size: 10, weight: "semibold", color: c.faint }),
          ]);

    const badges = [];
    if (match.year) badges.push(ui.badge(String(match.year), { tone: "neutral" }));
    if (match.rating) badges.push(ui.badge(String(match.rating), { tone: "orange", icon: "star" }));
    if (selected) badges.push(ui.badge("Ativo", { tone: "blue", icon: "check" }));

    return ui.row(
        {
            key: `match-${idx}`,
            w: 192,
            grow: 1,
            minW: 168,
            pad: 9,
            gap: 10,
            radius: 10,
            fill: selected ? c.blueBg : c.card,
            border: selected ? c.blue : undefined,
            borderWidth: selected ? 1.5 : 0,
            cursor: "pointer",
            align: "center",
            onPress() {
                selectMatchForWork(work, match);
                setStatus(null, "");
            },
        },
        [
            poster,
            ui.col({ grow: 1, minW: 0, gap: 3, align: "start" }, [
                ui.text(match.title, { size: 12, weight: "semibold", color: c.text, maxLines: 2, truncate: true }),
                match.originalTitle
                    ? ui.text(match.originalTitle, { size: 11, color: c.muted, maxLines: 1, truncate: true })
                    : null,
                ui.row({ w: "full", gap: 4, wrap: true, align: "center" }, badges),
            ].filter(Boolean)),
        ],
    );
}

function renderWorkFilesCard(work, c) {
    if (!work || work.entries.length <= 1) return null;
    const activeCount = activeEntriesOf(work).length;
    const headerRow = ui.row(
        {
            key: "btn-toggle-work-files",
            w: "full",
            px: 14,
            py: 9,
            gap: 8,
            align: "center",
            cursor: "pointer",
            onPress() { work.filesExpanded = !work.filesExpanded; },
        },
        [
            ui.icon({ name: work.filesExpanded ? "chevron-down" : "chevron-right", size: 13, tone: "muted" }),
            ui.text(`Arquivos incluídos (${activeCount}/${work.entries.length})`, {
                size: 12,
                weight: "medium",
                color: c.text,
                grow: 1,
            }),
            ui.text(work.filesExpanded ? "Ocultar" : "Mostrar", { size: 11, color: c.muted }),
        ],
    );
    if (!work.filesExpanded) {
        return ui.col({ w: "full", radius: 10, fill: c.card, clip: true }, [headerRow]);
    }
    const items = [headerRow, insetDivider(c)];
    for (let i = 0; i < work.entries.length; i++) {
        const entry = work.entries[i];
        const included = !work.excludedPaths.has(entry.fullPath);
        items.push(
            ui.row(
                { key: `subfile-row-${i}`, w: "full", px: 14, py: 6, gap: 8, align: "center" },
                [
                    ui.checkbox({
                        key: `subfile-check-${i}`,
                        checked: included,
                        label: entry.name,
                        onToggle() {
                            if (work.excludedPaths.has(entry.fullPath)) {
                                work.excludedPaths.delete(entry.fullPath);
                            } else {
                                work.excludedPaths.add(entry.fullPath);
                            }
                        },
                    }),
                    ui.icon({
                        name: entry.isDir ? "folder" : isVideoName(entry.name) ? "film" : "file",
                        size: 13,
                        tone: included ? "blue" : "faint",
                    }),
                    ui.text(entry.name, { size: 11, color: included ? c.text : c.faint, grow: 1, minW: 0, truncate: true, maxLines: 1 }),
                    entry.size > 0 ? ui.text(formatBytes(entry.size), { size: 11, color: c.muted, noWrap: true }) : null,
                ].filter(Boolean),
            ),
        );
    }
    return ui.col({ w: "full", radius: 10, fill: c.card, clip: true }, items);
}

function renderOrganizeColumn(c) {
    const work = getFocusedWork();
    if (!work) {
        return ui.col({ key: "col-organize", w: 360, minW: 280, grow: 2, gap: 12 }, [
            ui.row({ w: "full", px: 14, py: 18, radius: 10, fill: c.card, justify: "center" }, [
                ui.text("Nenhuma obra encontrada nesta pasta.", { size: 12, color: c.muted }),
            ]),
        ]);
    }
    const catObj = categoryById(work.category);
    const sel = activeEntriesOf(work);
    const cleanFolder = sanitizeSegment(work.folderName, MAX_SEGMENT_LEN);
    const activeTag = workTagOf(work);
    const st = workStatus(work);

    let matchesSection;
    if (work.searching) {
        matchesSection = ui.row(
            { key: "matches-grid", w: "full", px: 14, py: 14, gap: 10, radius: 10, fill: c.card, align: "center" },
            [
                ui.loader({ size: 15, tone: "blue" }),
                ui.text(`Buscando em ${catObj.provider === "anilist" ? "AniList" : "TMDB"}...`, { size: 12, color: c.muted }),
            ],
        );
    } else if (work.searchResults.length > 0) {
        matchesSection = ui.row(
            { key: "matches-grid", w: "full", gap: 8, wrap: true, align: "start" },
            work.searchResults.slice(0, MAX_MATCHES).map((m, i) => renderMatchCard(work, m, i, c)),
        );
    } else {
        matchesSection = ui.row(
            { key: "matches-grid", w: "full", px: 14, py: 12, gap: 8, radius: 10, fill: c.card, align: "center" },
            [
                ui.icon({ name: "search", size: 14, tone: "faint" }),
                ui.text(
                    work.errorText
                        ? work.errorText
                        : work.searchAttempted
                          ? "Nenhum resultado encontrado. Ajuste o título acima ou informe um ID (ex.: tmdb-movie-693134) e clique em Buscar."
                          : "Clique em Identificar selecionadas à esquerda para buscar em lote, ou em Buscar acima.",
                    { size: 12, color: c.muted, wrap: true, grow: 1, minW: 0 },
                ),
            ],
        );
    }

    const fallbackSeason = seasonNumFromText(work.seasonText, work.parsedSeasonHint);
    const previewRenames = !keepOriginal
        ? buildRenames(sel, cleanFolder || work.folderName, fallbackSeason, work.useSeason || catObj.defaultSeason || catObj.id === "animes", false)
        : null;
    const renameEntries = previewRenames ? Object.keys(previewRenames) : [];

    const orgChildren = [
        ui.row({ w: "full", px: 16, py: 11, gap: 12, align: "center", wrap: true }, [
            ui.col({ w: 116, minW: 104, gap: 2 }, [
                ui.text("Pasta da obra", { size: 12, weight: "medium", color: c.text }),
                ui.text("Nome da pasta com ID do TMDB / AniList", { size: 11, color: c.muted }),
            ]),
            ui.row({ grow: 1, minW: 160 }, [
                ui.input({
                    id: "folder",
                    value: work.folderName,
                    placeholder: "Título (Ano) [tmdb-movie-ID]",
                    onChange(ev) {
                        work.folderName = ev.value;
                        if (!TRAILING_TAG_RE.test(sanitizeSegment(ev.value, MAX_SEGMENT_LEN))) {
                            work.selectedMatchKey = "";
                        }
                    },
                }),
            ]),
        ]),
        insetDivider(c),
        ui.row({ w: "full", px: 16, py: 11, gap: 14, align: "center", wrap: true }, [
            ui.col({ grow: 1, minW: 136, gap: 2 }, [
                ui.text("Subpasta de temporada", { size: 12, weight: "medium", color: c.text }),
                ui.text("Ex.: Temporada 01", { size: 11, color: c.muted }),
            ]),
            ui.row({ gap: 10, align: "center" }, [
                ui.input({
                    id: "season",
                    w: 132,
                    value: work.seasonText,
                    placeholder: "Temporada 01",
                    disabled: !work.useSeason,
                    onChange(ev) { work.seasonText = ev.value; },
                }),
                ui.switch({
                    key: "toggle-season",
                    checked: work.useSeason,
                    label: "Subpasta de temporada",
                    onToggle() { work.useSeason = !work.useSeason; },
                }),
            ]),
        ]),
        insetDivider(c),
        ui.row({ w: "full", px: 16, py: 11, gap: 14, align: "center" }, [
            ui.col({ grow: 1, minW: 0, gap: 2 }, [
                ui.text("Manter nome original dos arquivos", { size: 12, weight: "medium", color: c.text }),
                ui.text("Preserva tags 1080p, DUAL, DUBLADO e fansub no nome do arquivo", { size: 11, color: c.muted, wrap: true }),
            ]),
            ui.switch({
                key: "toggle-keep-original",
                checked: keepOriginal,
                label: "Manter nome original dos arquivos",
                onToggle() {
                    keepOriginal = !keepOriginal;
                    savePrefs(work.category);
                },
            }),
        ]),
    ];

    if (!keepOriginal && renameEntries.length > 0) {
        orgChildren.push(
            insetDivider(c),
            ui.col(
                { key: "rename-preview", w: "full", px: 16, py: 10, gap: 3 },
                renameEntries.slice(0, 4).map((fp) => {
                    const orig = work.entries.find((e) => e.fullPath === fp);
                    return ui.text(`${orig ? orig.name : fp}  ->  ${previewRenames[fp]}`, {
                        size: 11,
                        color: c.muted,
                        truncate: true,
                        maxLines: 1,
                    });
                }),
            ),
        );
    }

    const orgGroup = ui.col({ w: "full", gap: 6 }, [
        ui.row({ w: "full", px: 2, gap: 8, align: "center", justify: "between" }, [
            ui.text("Organização desta obra", { size: 11, weight: "medium", color: c.muted }),
            activeTag ? ui.badge(activeTag, { tone: "neutral" }) : null,
        ].filter(Boolean)),
        ui.col({ key: "org-card", w: "full", radius: 10, fill: c.card, clip: true }, orgChildren),
    ]);

    const segItems = CATEGORIES.map((cat) => ({
        id: cat.id,
        label: cat.label,
        key: `cat-${cat.id}`,
    }));

    const colItems = [
        ui.row({ w: "full", gap: 8, wrap: true, align: "center", justify: "between" }, [
            ui.row({ gap: 8, align: "center", grow: 1, minW: 0 }, [
                ui.text(work.displayTitle, { size: 14, weight: "semibold", color: c.text, truncate: true, maxLines: 1 }),
                ui.badge(st.label, { tone: st.tone }),
            ]),
            ui.badge(catObj.provider === "anilist" ? "AniList · sem chave" : "TMDB · pt-BR", { tone: "blue" }),
        ]),
        ui.segmented({
            key: "cat-tabs",
            items: segItems,
            value: work.category,
            w: 332,
            label: "Categoria",
            onChange(ev) {
                const nextId = ev.value;
                if (!nextId || work.category === nextId) return;
                const nextCat = categoryById(nextId);
                cancelWorkSearch(work);
                work.category = nextCat.id;
                work.useSeason = nextCat.defaultSeason;
                work.selectedMatchKey = "";
                const tagMatch = sanitizeSegment(work.folderName, MAX_SEGMENT_LEN).match(TRAILING_TAG_RE);
                if (tagMatch) {
                    work.folderName = sanitizeSegment(tagMatch[1], MAX_SEGMENT_LEN);
                }
                savePrefs(nextCat.id);
                if (work.searchQuery.trim()) {
                    runSearchForWork(work, work.searchQuery);
                }
            },
        }),
        ui.row({ w: "full", gap: 8, align: "center" }, [
            ui.row({ grow: 1, minW: 0 }, [
                ui.input({
                    id: "search",
                    icon: "search",
                    loading: work.searching,
                    value: work.searchQuery,
                    placeholder: "Buscar título ou ID (ex.: tmdb-movie-693134)...",
                    onChange(ev) { work.searchQuery = ev.value; },
                    onSubmit(ev) { runSearchForWork(work, ev.value); },
                }),
            ]),
            ui.button("Buscar", {
                key: "btn-search",
                variant: "neutral",
                onPress() { runSearchForWork(work, work.searchQuery); },
            }),
        ]),
        ui.col({ w: "full", gap: 6 }, [
            ui.row({ w: "full", px: 2, gap: 8, align: "center" }, [
                ui.text(
                    work.searchResults.length > 0 ? `Resultados (${work.searchResults.length})` : "Resultados encontrados",
                    { size: 11, weight: "medium", color: c.muted, grow: 1 },
                ),
                ui.text("Clique em um card para aplicar", { size: 11, color: c.faint }),
            ]),
            matchesSection,
        ]),
        orgGroup,
    ];

    const filesCard = renderWorkFilesCard(work, c);
    if (filesCard) colItems.push(filesCard);

    return ui.col({ key: "col-organize", w: 360, minW: 280, grow: 2, gap: 12 }, colItems);
}

function renderFooter(c) {
    const focused = getFocusedWork();
    const { checked, ready } = transferableWorks();
    const pending = checked.length - ready.length;
    const totalItems = ready.reduce((sum, w) => sum + activeEntriesOf(w).length, 0);
    const canTransfer = !transferring && ready.length > 0;

    let leftCol;
    if (checked.length <= 1) {
        const target = checked[0] || focused;
        const catObj = categoryById(target ? target.category : "filmes");
        const savedRoot = target ? driveRoots[target.category] : null;
        const cleanFolder = target ? sanitizeSegment(target.folderName, MAX_SEGMENT_LEN) : "";
        const cleanSeason = target && target.useSeason ? sanitizeSegment(target.seasonText, MAX_SEGMENT_LEN) : "";
        const destParts = [];
        if (savedRoot) destParts.push(savedRoot.shortLabel);
        if (cleanFolder) destParts.push(cleanFolder);
        if (cleanSeason) destParts.push(cleanSeason);
        const destText = savedRoot
            ? (destParts.join("  ›  ") || savedRoot.shortLabel)
            : `Escolha a pasta de ${catObj.label} no Google Drive`;
        leftCol = ui.col({ grow: 1, minW: 180, gap: 2 }, [
            ui.row({ gap: 6, align: "center" }, [
                ui.icon({ name: "folder", size: 13, tone: savedRoot ? "blue" : "orange" }),
                ui.text("Destino no Google Drive", { size: 11, color: c.muted }),
                ui.text("Alterar pasta…", {
                    key: "btn-pick-active-root",
                    size: 11,
                    weight: "medium",
                    color: c.blueInk,
                    cursor: "pointer",
                    onPress() { pickCategoryRoot(catObj.id); },
                }),
            ]),
            ui.text(destText, {
                size: 12,
                weight: "medium",
                color: savedRoot ? c.text : c.amberInk,
                truncate: true,
                maxLines: 1,
            }),
        ]);
    } else {
        const badges = [];
        if (ready.length > 0) {
            badges.push(ui.badge(`${ready.length} ${ready.length === 1 ? "pronta" : "prontas"} (${totalItems} ${totalItems === 1 ? "item" : "itens"})`, { tone: "green", icon: "check" }));
        }
        if (pending > 0) {
            badges.push(ui.badge(`${pending} ${pending === 1 ? "pendente" : "pendentes"}`, { tone: "orange" }));
        }
        leftCol = ui.col({ grow: 1, minW: 180, gap: 4 }, [
            ui.row({ gap: 6, align: "center", wrap: true }, [
                ...badges,
                focused ? ui.text("Alterar pasta…", {
                    key: "btn-pick-active-root",
                    size: 11,
                    weight: "medium",
                    color: c.blueInk,
                    cursor: "pointer",
                    onPress() { pickCategoryRoot(focused.category); },
                }) : null,
            ].filter(Boolean)),
            ui.text(
                ready.length > 1
                    ? "Confirmação única listando todas as pastas de destino antes de mover"
                    : "Identifique as obras pendentes para mover tudo em um só passo",
                { size: 11, color: c.muted, truncate: true, maxLines: 1 },
            ),
        ]);
    }

    const submitLabel = transferring
        ? "Enviando..."
        : ready.length > 1
          ? `Mover ${ready.length} obras para o Google Drive`
          : checked.length > 1 && ready.length === 1
            ? "Mover 1 obra pronta para o Google Drive"
            : "Mover para o Google Drive";

    return ui.row(
        { key: "action-footer", w: "full", px: 16, py: 10, gap: 12, fill: c.page, align: "center", wrap: true },
        [
            leftCol,
            ui.button(submitLabel, {
                key: "btn-transfer",
                variant: "primary",
                icon: "upload",
                disabled: !canTransfer,
                onPress: triggerTransfer,
            }),
        ],
    );
}

module.exports = {
    name: "Media Organizer",
    version: "1.0",
    description: "Organize downloaded movies, TV shows, and anime into TMDB/AniList-tagged Google Drive folders",
    permissions: {
        writeRemote: true,
        network: [
            "api.themoviedb.org",
            "graphql.anilist.co",
            "image.tmdb.org",
            "s4.anilist.co",
        ],
    },
    settings: [
        {
            id: "tmdbApiKey",
            label: "TMDB API key or Read Access Token",
            description: "Required for Movies, TV Shows, Cartoons, and Novelas (themoviedb.org/settings/api). Not needed for Anime (AniList).",
            secret: true,
        },
    ],
    commands: [
        {
            id: "organize",
            label: "Organizar mídia (TMDB / AniList)",
            view(view, folder, listingVersion) {
                const dark = Boolean(view.dark);
                const c = themeColors(dark);
                loadFolder(folder, listingVersion || 0, false);

                const header = ui.row(
                    { w: "full", px: 16, py: 12, gap: 10, fill: c.page, align: "center", wrap: true },
                    [
                        ui.row({ w: 26, h: 26, radius: 7, fill: c.blueBg, center: true }, [
                            ui.icon({ name: "film", size: 14, tone: "blue" }),
                        ]),
                        ui.col({ grow: 1, minW: 180, gap: 1 }, [
                            ui.row({ gap: 6, align: "center" }, [
                                ui.text("Organizador de mídia", { size: 15, weight: "semibold", color: c.text }),
                                ui.badge("v1.0", { tone: "neutral" }),
                            ]),
                            ui.text("Identifica pelo TMDB / AniList e organiza pastas no Google Drive", {
                                size: 11,
                                color: c.muted,
                                truncate: true,
                            }),
                        ]),
                        ui.button(`Pastas no Drive (${rootCount()}/${CATEGORIES.length})`, {
                            key: "btn-toggle-roots",
                            variant: "neutral",
                            icon: "folder",
                            onPress() { showRootsPanel = !showRootsPanel; },
                        }),
                        ui.button("Atualizar", {
                            key: "btn-refresh",
                            variant: "ghost",
                            icon: "refresh",
                            onPress() { loadFolder(folder, listingVersion || 0, true); },
                        }),
                    ],
                );

                const bodyItems = [];
                if (showRootsPanel) bodyItems.push(renderRootsPanel(c));
                const banner = renderBanner(c);
                if (banner) bodyItems.push(banner);
                bodyItems.push(
                    ui.row(
                        { w: "full", gap: 14, wrap: true, align: "start" },
                        [renderWorksColumn(c), renderOrganizeColumn(c)],
                    ),
                );

                return ui.col({ w: "full", h: "full", fill: c.page }, [
                    header,
                    ui.box({ w: "full", h: 1, fill: c.line }),
                    ui.col(
                        { w: "full", grow: 1, minH: 0, px: 16, py: 12, gap: 12, scrollY: true },
                        bodyItems,
                    ),
                    ui.box({ w: "full", h: 1, fill: c.line }),
                    renderFooter(c),
                ]);
            },
        },
    ],
};
