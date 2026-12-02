// Stateless for repeated checks. Text sanitizers use global copies for replacement.
export const PROVIDER_CREDENTIAL =
  /\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{16,}|sk_(?:test|live)_[A-Za-z0-9]{16,}|xox[abprs]-[A-Za-z0-9-]{10,}|(?:AKIA|ASIA)[0-9A-Z]{16}|glpat-[A-Za-z0-9_-]{16,}|npm_[A-Za-z0-9]{30,}|AGE-SECRET-KEY-[A-Z0-9]{20,})\b/;
export const JWT_CREDENTIAL =
  /\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{8,}/;

// Match PWD as a key component so names such as PWDHASH remain ordinary.
export const PASSWORD_OR_SESSION_KEY_PART =
  "(?<![A-Za-z])PWD(?![A-Za-z])|COOKIE|SESSION_?(?:ID|KEY)";
