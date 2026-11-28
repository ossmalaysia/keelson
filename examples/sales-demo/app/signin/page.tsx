import { redirect } from "next/navigation";
import { keelsonAs } from "@/lib/keelson";
import { currentToken } from "@/lib/session";

export const dynamic = "force-dynamic";

/** Public demo accounts to show on this page, from the DEMO_ACCOUNTS setting (JSON). Empty outside the demo. */
type DemoAccount = { name: string; secret: string; role: string; sees: string };
function demoAccounts(): DemoAccount[] {
  try {
    const list = JSON.parse(process.env.DEMO_ACCOUNTS ?? "[]");
    return Array.isArray(list) ? list : [];
  } catch {
    return [];
  }
}

export default async function SignIn({ searchParams }: Readonly<{ searchParams: Promise<{ error?: string }> }>) {
  const token = await currentToken();
  if (token && (await keelsonAs(token).whoami().then(() => true, () => false))) redirect("/");
  const { error } = await searchParams;
  return (
    <div className="prose">
      <h1>Sign in to the demo</h1>
      <p className="sub">
        You sign in on Keelson&apos;s own page, the same way Claude and other AI clients do. This app never sees your password: it
        gets a token that acts as you, and Keelson decides what that person may see and change.
      </p>
      {error && <div className="refusal" role="alert"><b>Sign-in did not finish</b>Please try again.</div>}
      <div className="accounts">
        {demoAccounts().map((a) => (
          <div className="panel" key={a.name}>
            <span className="pill">{a.role}</span>
            <p style={{ margin: "10px 0 6px" }}>{a.sees}</p>
            <p className="sub" style={{ margin: 0 }}>
              User name <code>{a.name}</code> · password <code>{a.secret}</code>
            </p>
          </div>
        ))}
      </div>
      <a className="btn primary signin" href="/auth/login">Sign in with Keelson</a>
      <p className="sub" style={{ marginTop: 16 }}>
        Sign in as one, then sign out and try the other: the same pipeline shows different deals and fields, because the rules
        live in Keelson, not in this app.
      </p>
    </div>
  );
}
