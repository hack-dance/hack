import Link from "next/link";
import { SitePage, sitePageMetadata } from "@/components/site-page";
import { issuesUrl, securityPolicyUrl } from "@/lib/site-pages";

export const metadata = sitePageMetadata("/support");

export default function Support() {
  return (
    <SitePage path="/support">
      <p>
        Hack is open-source software. Support is best effort: there is no paid
        support plan, no guaranteed response time and no service-level
        commitment.
      </p>

      <h2>Where to get help</h2>
      <ul>
        <li>
          Read the <Link href="/docs">docs</Link>. The{" "}
          <Link href="/docs/v5/troubleshooting">troubleshooting page</Link>{" "}
          starts with <code>hack doctor</code>, which checks your setup and
          reports what it finds.
        </li>
        <li>
          Search the <a href={issuesUrl}>issues on GitHub</a>, and open one if
          your problem is not there. Issues are public. This covers the{" "}
          <code>hack</code> CLI, the <code>hack</code> and <code>hack-mcp</code>{" "}
          agent plugins, and the docs.
        </li>
      </ul>

      <h2>What to put in a report</h2>
      <ul>
        <li>
          The version from <code>hack version</code>, and the channel (stable or
          next) if you know it.
        </li>
        <li>Your operating system and processor architecture.</li>
        <li>
          The command you ran, what happened and what you expected. If the
          command has a <code>--json</code> form, include the error code it
          reports.
        </li>
        <li>
          The findings from <code>hack doctor</code> that relate to the problem.
        </li>
      </ul>
      <p>
        Issues are public, so take private details out first: secrets, tokens,
        host names, user names, file paths, and project or company names.
        Summarize logs instead of pasting them. The issue form carries the full
        checklist.
      </p>
      <p>
        If you use the Hack agent plugin, its <code>hack-feedback</code> skill
        drafts a report offline with the same checklist. It posts nothing until
        you confirm where the report goes and approve the exact text.
      </p>

      <h2>Security problems</h2>
      <p>
        Do not put the details of a suspected vulnerability in a public issue.
        Follow the <a href={securityPolicyUrl}>security policy</a>:
      </p>
      <ul>
        <li>
          If the repository&apos;s Security tab offers{" "}
          <strong>Report a vulnerability</strong>, use it.
        </li>
        <li>
          If it does not, open an issue that asks for a private follow-up
          channel. Put no exploit details, reproduction steps or secret values
          in that issue.
        </li>
      </ul>
      <p>
        The policy lists response targets for vulnerability reports. They are
        targets, not guarantees.
      </p>
    </SitePage>
  );
}
