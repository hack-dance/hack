import type { Metadata } from "next";
import { Providers } from "@/components/providers";
import { description, tagline } from "@/lib/home";
import "./global.css";
export const metadata: Metadata = {
  metadataBase: new URL("https://hack.foo"),
  title: {
    default: `hack.foo — ${tagline.charAt(0).toLowerCase()}${tagline.slice(1)}`,
    template: "%s | Hack",
  },
  description,
  // The Hack symbol with no tile behind it. The SVG follows the colour scheme
  // by itself; the PNGs are the fallback for browsers that skip SVG icons.
  icons: {
    icon: [
      { url: "/brand/favicon.svg", type: "image/svg+xml" },
      {
        url: "/brand/favicon-light.png",
        type: "image/png",
        sizes: "96x96",
        media: "(prefers-color-scheme: light)",
      },
      {
        url: "/brand/favicon-dark.png",
        type: "image/png",
        sizes: "96x96",
        media: "(prefers-color-scheme: dark)",
      },
    ],
    apple: "/brand/apple-touch-icon.png",
  },
};
export default function Layout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en" suppressHydrationWarning>
      <body>
        <Providers>{children}</Providers>
      </body>
    </html>
  );
}
