import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  output: "export",
  poweredByHeader: false,
  trailingSlash: true,
  experimental: {
    // One root layout per language (app/(en), app/(zh)); the 404 page has its own.
    globalNotFound: true,
  },
};

export default nextConfig;
