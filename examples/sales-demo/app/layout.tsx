import type { Metadata } from "next";
import Link from "next/link";
import "./globals.css";

export const metadata: Metadata = {
  title: "Keelson sales demo",
  description: "A Next.js sales app generated with Claude Code on a Keelson backend.",
  icons: { icon: "/icon.png" },
};

export default function RootLayout({ children }: Readonly<{ children: React.ReactNode }>) {
  return (
    <html lang="en">
      <body>
        <div className="banner">
          Live demo: a Next.js front-end written by Claude Code, on a shared Keelson backend. Anyone can change this data.{" "}
          <Link href="/how">How it was built</Link>
        </div>
        <header className="top">
          <Link href="/" className="brand">
            <img src="/icon.png" alt="" width={30} height={30} />
            <span>Acme Sales</span>
          </Link>
          <nav>
            <Link href="/">Pipeline</Link>
            <Link href="/companies">Companies</Link>
            <Link href="/contacts">Contacts</Link>
            <Link href="/how">How it was built</Link>
          </nav>
        </header>
        <main>{children}</main>
        <footer>
          Backend: <a href="https://keelson.ossmalaysia.com">Keelson</a>, open source.{" "}
          <a href="https://github.com/ossmalaysia/keelson/tree/main/examples/sales-demo">Source of this demo</a>
        </footer>
      </body>
    </html>
  );
}
