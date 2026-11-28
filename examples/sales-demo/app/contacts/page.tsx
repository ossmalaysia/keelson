import type { KRecord } from "@/lib/keelson";
import { session } from "@/lib/session";
import { formFields } from "@/lib/form-fields";
import { RecordForm } from "../record-form";

export const dynamic = "force-dynamic";
type Contact = KRecord & { name: string; email?: string; phone?: string; company: string; primary?: boolean };
type Company = KRecord & { name: string };

export default async function Contacts() {
  const keelson = await session();
  const [meta, contacts, companies] = await Promise.all([keelson.meta(), keelson.list<Contact>("Contact"), keelson.list<Company>("Company")]);
  const names = new Map(companies.map((c) => [c.id, c.name]));
  return (
    <>
      <h1>Contacts</h1>
      <p className="sub">{contacts.length} people across {companies.length} companies. The form below is built from the contract.</p>
      <RecordForm entity="Contact" fields={formFields(meta, "Contact", { Company: companies.map((c) => ({ id: c.id, name: c.name })) })} />
      <div className="table-wrap"><table>
        <thead><tr><th>Name</th><th>Company</th><th>Email</th><th>Phone</th><th></th></tr></thead>
        <tbody>
          {contacts.map((c) => (
            <tr key={c.id}>
              <td><b>{c.name}</b></td>
              <td>{names.get(c.company) ?? "-"}</td>
              <td>{c.email ? <a href={`mailto:${c.email}`}>{c.email}</a> : "-"}</td>
              <td>{c.phone ? <a href={`tel:${c.phone.replace(/[^+\d]/g, "")}`}>{c.phone}</a> : "-"}</td>
              <td>{c.primary ? <span className="pill">Main contact</span> : ""}</td>
            </tr>
          ))}
        </tbody>
      </table></div>
    </>
  );
}
