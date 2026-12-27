import Link from "next/link";
import { SitePage, sitePageMetadata } from "@/components/site-page";
import { licenseUrl, thirdPartyNotices } from "@/lib/site-pages";

export const metadata = sitePageMetadata("/terms");

export default function Terms() {
  return (
    <SitePage path="/terms">
      <p>
        This page points to the license texts in Hack&apos;s repository. It adds
        no terms of its own.
      </p>

      <h2>Hack&apos;s license</h2>
      <p>
        Hack&apos;s source is published under the{" "}
        <a href={licenseUrl}>MIT License</a>. The same license file is in the
        repository for v4 (stable) and v5 (prerelease), and the{" "}
        <code>hack</code> and <code>hack-mcp</code> plugin manifests name the
        same license.
      </p>
      <p>The license permits the following uses.</p>
      <blockquote>
        <p>
          to use, copy, modify, merge, publish, distribute, sublicense, and/or
          sell copies of the Software
        </p>
      </blockquote>
      <p>The license also requires you to include both notices.</p>
      <blockquote>
        <p>
          The above copyright notice and this permission notice shall be
          included in all copies or substantial portions of the Software.
        </p>
      </blockquote>
      <p>
        Read the <a href={licenseUrl}>full license</a> for the warranty and
        liability provisions.
      </p>

      <h2>Third-party notices</h2>
      <p>The v5 repository includes the following third-party notices.</p>
      <ul>
        {thirdPartyNotices.map((notice) => (
          <li key={notice.url}>
            <a href={notice.url}>{notice.name}</a>, used by {notice.use}.
          </li>
        ))}
      </ul>
      <p>
        For other dependencies, check the licenses that accompany their
        packages, container images and tools.
      </p>

      <h2>Related pages</h2>
      <p>
        See <Link href="/support">Support</Link> for help and{" "}
        <Link href="/privacy">Privacy</Link> for the network requests Hack
        makes.
      </p>
    </SitePage>
  );
}
