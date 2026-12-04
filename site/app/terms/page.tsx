import Link from "next/link";
import { SitePage, sitePageMetadata } from "@/components/site-page";
import { issuesUrl, licenseUrl, securityPolicyUrl } from "@/lib/site-pages";

export const metadata = sitePageMetadata("/terms");

export default function Terms() {
  return (
    <SitePage path="/terms">
      <p>
        These terms cover the hack.foo website and the Hack listings in agent
        plugin directories. By using them you accept these terms.
      </p>

      <h2>The software</h2>
      <p>
        Hack, including the <code>hack</code> CLI and the <code>hack</code> and{" "}
        <code>hack-mcp</code> plugins, is published with its source. Your right
        to use, copy, change and share it comes from the{" "}
        <a href={licenseUrl}>licence in the repository</a>. Where these terms
        and that licence differ about the software, the licence applies.
      </p>

      <h2>No warranty</h2>
      <p>
        The software, the website and the docs are provided as they are, without
        warranty of any kind, as far as the law allows. Hack runs your
        project&apos;s commands and containers on your machine with your
        permissions. It is not a sandbox. You are responsible for what you run
        with it and for your own data and backups.
      </p>

      <h2>Limit of liability</h2>
      <p>
        As far as the law allows, Hack Dance LLC and the contributors to Hack
        are not liable for any claim, damages or other liability that comes from
        the software, the website or the docs, or from using them. The licence
        in the repository says the same about the software.
      </p>

      <h2>Using the website</h2>
      <ul>
        <li>
          You may read, link to and quote the site. Automated reading at a
          reasonable rate is welcome; <a href="/llms.txt">llms.txt</a> is there
          for it.
        </li>
        <li>Do not disrupt the site or try to overload it.</li>
        <li>
          Do not attack it or try to get past its access controls. If you find a
          security problem, report it as the{" "}
          <a href={securityPolicyUrl}>security policy</a> describes.
        </li>
        <li>
          Do not present yourself, or anything you publish, as made or endorsed
          by Hack Dance LLC when it is not.
        </li>
      </ul>

      <h2>Other services</h2>
      <p>
        Hack works with tools and services from other providers, such as Docker,
        container registries, GitHub and your agent client. Your use of those,
        and of the plugin directory where you found Hack, is under their terms.
      </p>

      <h2>Names and logo</h2>
      <p>
        The names Hack and Hack Dance and the Hack logo belong to Hack Dance
        LLC. You may use them to refer to the project. Do not use them in a way
        that suggests Hack Dance LLC makes or endorses your product or service.
      </p>

      <h2>Support and privacy</h2>
      <p>
        Support is best effort; see <Link href="/support">Support</Link>. What
        Hack does and does not collect is on the{" "}
        <Link href="/privacy">Privacy</Link> page.
      </p>

      <h2>Changes</h2>
      <p>
        Changes to these terms are posted on this page, with a new date at the
        top.
      </p>

      <h2>Questions</h2>
      <p>
        Open an <a href={issuesUrl}>issue on GitHub</a>.
      </p>
    </SitePage>
  );
}
