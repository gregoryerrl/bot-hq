"""Policy checks for the research worker's local stdio facade."""
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import MagicMock, patch

path = Path(__file__).resolve().parents[2] / "src/native/driver/research_mcp.py"
spec = importlib.util.spec_from_file_location("research_mcp", path)
facade = importlib.util.module_from_spec(spec)
spec.loader.exec_module(facade)


class ResearchScope(unittest.TestCase):
    def setUp(self):
        self.discord = {"server":"discord","tool":"discord_get_messages","fixed":{"channel_id":"123"},"parameters":{"before":{},"limit":{}}}

    def test_repo_citations_match_git_lines_and_directory_boundaries(self):
        snapshot={"files":{"src/file":"a\fb\nc\r\n","src-old/file":"c"},"skipped":0}
        result=facade.repo_lookup(snapshot,"repo_search",{"path":"./src","pattern":"c"})
        hits=json.loads(result["content"][0]["text"])["hits"]
        self.assertEqual(hits,[{"path":"src/file","line":2,"excerpt":"c"}])

    def test_channel_cannot_be_overridden_and_bad_arguments_never_reach_source(self):
        with patch.object(facade,"upstream") as upstream:
            for args in [{"channel_id":"456"},{"limit":21},{"limit":True},{"before":"not an ID"}]:
                with self.assertRaises(ValueError):
                    facade.call(self.discord,args)
            upstream.assert_not_called()
            facade.call(self.discord,{"before":"789"})
            upstream.assert_called_once_with("discord","discord_get_messages",{"channel_id":"123","before":"789","limit":5})

    def test_only_verified_read_tools_reach_generic_connector(self):
        with tempfile.TemporaryDirectory() as directory:
            registry = Path(directory)/"registry.json"
            registry.write_text(json.dumps({"mcpServers":{"fixture":{"command":"unused"}}}))
            for hints,accepted in [({},False),({"readOnlyHint":False},False),({"readOnlyHint":True,"destructiveHint":True},False),({"readOnlyHint":True},True)]:
                proc = MagicMock()
                responses=[{},{"tools":[{"name":"sample","annotations":hints}]},{"content":[{"type":"text","text":"source"}]}]
                with patch.object(sys,"argv",["proxy","scope",str(registry)]), patch.object(facade.subprocess,"Popen",return_value=proc), patch.object(facade,"request",side_effect=responses) as request:
                    if accepted:
                        facade.upstream("fixture","sample",{})
                    else:
                        with self.assertRaises(ValueError):
                            facade.upstream("fixture","sample",{})
                    self.assertEqual([c.args[2] for c in request.call_args_list],["initialize","tools/list"]+(["tools/call"] if accepted else []))

if __name__ == "__main__":
    unittest.main()
