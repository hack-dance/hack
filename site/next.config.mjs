import { createMDX } from "fumadocs-mdx/next";

const withMDX = createMDX();
export default withMDX({
  poweredByHeader: false,
  reactStrictMode: true,
  outputFileTracingIncludes: {
    "/api/docs-markdown/**": ["./public/docs/**/*"],
  },
  rewrites() {
    return Promise.resolve({
      beforeFiles: [
        {
          source: "/:prefix(docs).:ext(md)",
          destination: "/api/docs-markdown/:prefix/:ext",
        },
        {
          source: "/:prefix(docs)/:path+.:ext(md)",
          destination: "/api/docs-markdown/:prefix/:ext/:path+",
        },
      ],
    });
  },
});
