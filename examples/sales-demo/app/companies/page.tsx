import type { KRecord } from "@/lib/keelson";
import { session } from "@/lib/session";
import { formFields } from "@/lib/form-fields";
import { RecordForm } from "../record-form";

export const dynamic = "force-dynamic";
type Company = KRecord & { name: string; industry?: string; website?: string; employees?: number; active?: boolean };
type Deal = KRecord & { company: string; stage: string };

export default async function Companies() {
  const keelson = await session();
  const [meta, companies, deals] = await Promise.all([keelson.meta(), keelson.list<Company>("Company"), keelson.list<Deal>("Deal")]);
  return (
    <>
      <h1>Companies</h1>
      <p className="sub">{companies.length} companies, read from Keelson&apos;s REST API. The form below is built from the contract.</p>
      <RecordForm entity="Company" fields={formFields(meta, "Company")} />
      <div className="table-wrap"><table>
        <thead><tr><th>Name</th><th>Industry</th><th>Website</th><th>Employees</th><th>Deals</th><th>Status</th></tr></thead>
        <tbody>
          {companies.map((c) => (
            <tr key={c.id}>
              <td><b>{c.name}</b></td>
              <td>{c.industry ?? "-"}</td>
              <td>{c.website ? <a href={c.website} target="_blank" rel="noopener">{c.website.replace(/^https?:\/\//, "")}</a> : "-"}</td>
              <td>{c.employees ?? "-"}</td>
              <td>{deals.filter((d) => d.company === c.id).length}</td>
              <td>{c.active === false ? "Inactive" : <span className="pill">Active</span>}</td>
            </tr>
          ))}
        </tbody>
      </table></div>
    </>
  );
}
