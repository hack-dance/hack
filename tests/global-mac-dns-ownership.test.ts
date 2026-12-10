import { expect, test } from "bun:test";
import {
  checkMacDnsmasqBrewOwnership,
  DNSMASQ_BREW_OWNERSHIP_CHECK,
} from "../src/commands/global-mac-dns.ts";

type FakeEntry = {
  readonly uid: number;
  readonly isDir?: boolean;
};

function makeFakeFs(entries: Readonly<Record<string, FakeEntry>>) {
  return {
    lstat: async (path: string) => {
      const entry = entries[path];
      if (!entry) {
        throw Object.assign(new Error(`ENOENT: ${path}`), { code: "ENOENT" });
      }
      return {
        uid: entry.uid,
        isDirectory: () => entry.isDir === true,
      };
    },
    readdir: async (path: string) => {
      const prefix = `${path}/`;
      const children = new Set<string>();
      for (const key of Object.keys(entries)) {
        if (key.startsWith(prefix)) {
          const rest = key.slice(prefix.length);
          const first = rest.split("/")[0];
          if (first) {
            children.add(first);
          }
        }
      }
      return [...children];
    },
  };
}

test("checkMacDnsmasqBrewOwnership warns with exact recovery command when opt, linked, or Cellar dnsmasq paths are root-owned", async () => {
  const prefix = "/opt/homebrew";
  const fs = makeFakeFs({
    [prefix]: { uid: 501, isDir: true },
    [`${prefix}/opt/dnsmasq`]: { uid: 0 },
    [`${prefix}/var/homebrew/linked/dnsmasq`]: { uid: 0 },
    [`${prefix}/Cellar/dnsmasq`]: { uid: 501, isDir: true },
    [`${prefix}/Cellar/dnsmasq/2.90`]: { uid: 501, isDir: true },
    [`${prefix}/Cellar/dnsmasq/2.90/sbin`]: { uid: 501, isDir: true },
    [`${prefix}/Cellar/dnsmasq/2.90/sbin/dnsmasq`]: { uid: 0 },
  });

  const result = await checkMacDnsmasqBrewOwnership({
    brewPrefix: async () => prefix,
    ...fs,
  });

  expect(result.name).toBe(DNSMASQ_BREW_OWNERSHIP_CHECK);
  expect(result.status).toBe("warn");
  expect(result.message).toContain(`${prefix}/opt/dnsmasq`);
  expect(result.message).toContain(`${prefix}/var/homebrew/linked/dnsmasq`);
  expect(result.message).toContain(
    `${prefix}/Cellar/dnsmasq/2.90/sbin/dnsmasq`
  );
  expect(result.message).toContain(
    `sudo brew services stop dnsmasq && sudo chown -hR "$(id -un):admin" ${prefix}/opt/dnsmasq ${prefix}/var/homebrew/linked/dnsmasq ${prefix}/Cellar/dnsmasq && (brew upgrade dnsmasq; sudo brew services start dnsmasq)`
  );
});

test("checkMacDnsmasqBrewOwnership warns on Intel Mac layout where /usr/local is root-owned but Cellar is user-owned", async () => {
  const prefix = "/usr/local";
  const fs = makeFakeFs({
    [prefix]: { uid: 0, isDir: true },
    [`${prefix}/Cellar`]: { uid: 501, isDir: true },
    [`${prefix}/opt/dnsmasq`]: { uid: 0 },
    [`${prefix}/Cellar/dnsmasq`]: { uid: 501, isDir: true },
    [`${prefix}/Cellar/dnsmasq/2.90/sbin/dnsmasq`]: { uid: 0 },
  });

  const result = await checkMacDnsmasqBrewOwnership({
    brewPrefix: async () => prefix,
    ...fs,
  });

  expect(result.status).toBe("warn");
  expect(result.message).toContain(`${prefix}/opt/dnsmasq`);
  expect(result.message).toContain(
    `${prefix}/Cellar/dnsmasq/2.90/sbin/dnsmasq`
  );
  expect(result.message).toContain(
    `sudo brew services stop dnsmasq && sudo chown -hR "$(id -un):admin" ${prefix}/opt/dnsmasq ${prefix}/Cellar/dnsmasq && (brew upgrade dnsmasq; sudo brew services start dnsmasq)`
  );
});

test("checkMacDnsmasqBrewOwnership shell-quotes Homebrew prefixes containing spaces", async () => {
  const prefix = "/opt/My Brew";
  const fs = makeFakeFs({
    [prefix]: { uid: 501, isDir: true },
    [`${prefix}/Cellar`]: { uid: 501, isDir: true },
    [`${prefix}/opt/dnsmasq`]: { uid: 0 },
  });

  const result = await checkMacDnsmasqBrewOwnership({
    brewPrefix: async () => prefix,
    ...fs,
  });

  expect(result.status).toBe("warn");
  expect(result.message).toContain(`'${prefix}/opt/dnsmasq'`);
});

test("checkMacDnsmasqBrewOwnership returns ok when paths are user-owned, absent, or Homebrew install is root-owned", async () => {
  const userOwned = await checkMacDnsmasqBrewOwnership({
    brewPrefix: async () => "/opt/homebrew",
    ...makeFakeFs({
      "/opt/homebrew": { uid: 501, isDir: true },
      "/opt/homebrew/Cellar": { uid: 501, isDir: true },
      "/opt/homebrew/opt/dnsmasq": { uid: 501 },
      "/opt/homebrew/var/homebrew/linked/dnsmasq": { uid: 501 },
      "/opt/homebrew/Cellar/dnsmasq": { uid: 501, isDir: true },
      "/opt/homebrew/Cellar/dnsmasq/2.90": { uid: 501, isDir: true },
      "/opt/homebrew/Cellar/dnsmasq/2.90/sbin": { uid: 501, isDir: true },
      "/opt/homebrew/Cellar/dnsmasq/2.90/sbin/dnsmasq": { uid: 501 },
    }),
  });
  expect(userOwned.status).toBe("ok");

  const noBrew = await checkMacDnsmasqBrewOwnership({
    brewPrefix: async () => null,
  });
  expect(noBrew.status).toBe("ok");
  expect(noBrew.message).toContain("skipped");

  const rootCellar = await checkMacDnsmasqBrewOwnership({
    brewPrefix: async () => "/opt/homebrew",
    ...makeFakeFs({
      "/opt/homebrew": { uid: 0, isDir: true },
      "/opt/homebrew/Cellar": { uid: 0, isDir: true },
      "/opt/homebrew/opt/dnsmasq": { uid: 0 },
    }),
  });
  expect(rootCellar.status).toBe("ok");
  expect(rootCellar.message).toContain("root-owned");

  const notInstalled = await checkMacDnsmasqBrewOwnership({
    brewPrefix: async () => "/opt/homebrew",
    ...makeFakeFs({
      "/opt/homebrew": { uid: 501, isDir: true },
      "/opt/homebrew/Cellar": { uid: 501, isDir: true },
    }),
  });
  expect(notInstalled.status).toBe("ok");
  expect(notInstalled.message).toContain("not installed");
});
