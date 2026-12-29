import path from "node:path";
import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  // Static HTML in out/, for any static host.
  output: "export",
  // privacy/index.html, not privacy.html beside a folder privacy/, which some hosts answer with 404.
  trailingSlash: true,
  images: { unoptimized: true },
  reactStrictMode: true,
  // The repository's root: the screenshots come from docs/images.
  turbopack: { root: path.join(import.meta.dirname, "../..") },
};

export default nextConfig;
