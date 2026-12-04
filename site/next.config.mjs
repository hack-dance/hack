import { createMDX } from "fumadocs-mdx/next";

const withMDX = createMDX();
export default withMDX({
  poweredByHeader: false,
  reactStrictMode: true,
  outputFileTracingIncludes: {
    "/api/docs-markdown/[...slug]": ["./public/docs/**/*"],
  },
  redirects() {
    return Promise.resolve([
      {
        source: "/docs.md",
        destination: "/docs/v5.md",
        permanent: false,
      },
    ]);
  },
  rewrites() {
    return Promise.resolve({
      beforeFiles: [
        {
          source: "/docs/:path+.md",
          destination: "/api/docs-markdown/:path+",
        },
      ],
    });
  },
});
