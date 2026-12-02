/**
 * Renderer-independent localization helper with strict fallback and key parity verification.
 * Keeps all localized text cleanly separated from rendering logic and vector assets.
 */

export function getNestedValue(obj, dottedKey) {
  if (!obj || typeof dottedKey !== "string") return undefined;
  return dottedKey.split(".").reduce((acc, part) => {
    if (acc && Object.prototype.hasOwnProperty.call(acc, part)) {
      return acc[part];
    }
    return undefined;
  }, obj);
}

export function flattenKeys(obj, prefix = "") {
  const out = [];
  for (const [key, value] of Object.entries(obj || {})) {
    const full = prefix ? `${prefix}.${key}` : key;
    if (value && typeof value === "object" && !Array.isArray(value)) {
      out.push(...flattenKeys(value, full));
    } else {
      out.push(full);
    }
  }
  return out.sort();
}

export function createTranslator(catalogs, initialLocale = "en") {
  let currentLocale = catalogs[initialLocale] ? initialLocale : "en";

  function setLocale(locale) {
    if (catalogs[locale]) {
      currentLocale = locale;
    }
  }

  function getLocale() {
    return currentLocale;
  }

  function t(key, vars = {}) {
    const active = catalogs[currentLocale];
    const fallback = catalogs.en;
    let template = getNestedValue(active, key);
    if (template === undefined) {
      template = getNestedValue(fallback, key);
    }
    if (template === undefined) {
      return `[missing:${key}]`;
    }
    return String(template).replace(/\{(\w+)\}/g, (_, name) =>
      Object.prototype.hasOwnProperty.call(vars, name) ? String(vars[name]) : `{${name}}`
    );
  }

  return { t, setLocale, getLocale };
}
