import { Link } from "react-router-dom";
import { ContextLibrary } from "../app/ContextLibrary";
import { HOSTED_BASE } from "./shellSetting";

/** A project's own files in the Context Library, over the page's whole width:
 *  the Library's tree and editor, kept to this project. */
export function ProjectLibrary({ project }: { project: string }) {
  return (
    <section className="rl-full" aria-label="Library">
      <p className="rl-note">
        Only this project&apos;s files. <Link to={`${HOSTED_BASE}/cl`}>Open the whole Library</Link>
      </p>
      <div className="rl-fullbody rl-hosted rl-skin">
        <ContextLibrary only={project} />
      </div>
    </section>
  );
}
