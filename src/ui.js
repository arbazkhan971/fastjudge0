const SAMPLES = {
  46: 'read name\necho "Hello, $name!"',
  50: '#include <stdio.h>\nint main(){char s[64];scanf("%63s",s);printf("Hello, %s!\\n",s);return 0;}',
  54: '#include <iostream>\n#include <string>\nint main(){std::string s;std::cin>>s;std::cout<<"Hello, "<<s<<"!\\n";}',
  60: 'package main\nimport "fmt"\nfunc main(){var s string;fmt.Scan(&s);fmt.Printf("Hello, %s!\\n",s)}',
  62: 'import java.util.*;public class Main{public static void main(String[]a){System.out.println("Hello, "+new Scanner(System.in).next()+"!");}}',
  63: 'const s = require("fs").readFileSync(0,"utf8").trim(); console.log(`Hello, ${s}!`);',
  68: '<?php $s=trim(fgets(STDIN)); echo "Hello, $s!\\n"; ?>',
  71: 's = input().strip()\nprint(f"Hello, {s}!")',
  73: 'use std::io::{self,Read};fn main(){let mut s=String::new();io::stdin().read_to_string(&mut s).unwrap();println!("Hello, {}!",s.trim());}',
  74: 'declare function require(n:string):any;const s:string=require("fs").readFileSync(0,"utf8").trim();console.log(`Hello, ${s}!`);',
  82: "SELECT 'Hello, FastJudge0!';"
};

const hdr = () => {
  const t = document.getElementById('tok').value.trim();
  return t ? { 'X-Auth-Token': t } : {};
};

async function refreshMeta() {
  try {
    const l = await fetch('/languages', { headers: hdr() }).then((r) => (r.ok ? r.json() : []));
    const sel = document.getElementById('lang');
    if (sel.options.length === 0 && Array.isArray(l)) {
      l.filter((x) => x.id !== 89).forEach((x) => {
        const o = document.createElement('option');
        o.value = x.id;
        o.textContent = `${x.id} — ${x.name}`;
        if (x.id === 71) o.selected = true;
        sel.appendChild(o);
      });
      sel.onchange = () => {
        if (SAMPLES[sel.value]) document.getElementById('src').value = SAMPLES[sel.value];
      };
    }
    const m = await fetch('/metrics', { headers: hdr() }).then((r) => (r.ok ? r.json() : null));
    if (m) {
      document.getElementById('m_subs').textContent = m.total_submissions ?? '-';
      document.getElementById('m_hits').textContent = m.compile_cache_hits ?? '-';
      document.getElementById('m_wrk').textContent = `${m.workers_active}/${m.workers_total}`;
      document.getElementById('m_p95').textContent = m.latency_ms?.p95 ?? '-';
    }
  } catch {}
}

document.getElementById('run').onclick = async () => {
  const btn = document.getElementById('run');
  const st = document.getElementById('st');
  btn.disabled = true;
  st.className = 'pill';
  st.textContent = 'Streaming...';
  document.getElementById('out').textContent = '';
  document.getElementById('err').textContent = '';
  try {
    const exp = document.getElementById('exp').value;
    const body = {
      language_id: Number(document.getElementById('lang').value || 71),
      source_code: document.getElementById('src').value,
      stdin: document.getElementById('sin').value,
      ...(exp ? { expected_output: exp } : {})
    };
    const resp = await fetch('/submissions/stream?base64_encoded=false', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...hdr() },
      body: JSON.stringify(body)
    });
    if (!resp.ok || !resp.body) {
      const txt = await resp.text();
      st.className = 'pill err';
      st.textContent = `HTTP ${resp.status}`;
      document.getElementById('err').textContent = txt;
      return;
    }
    const reader = resp.body.getReader();
    const decoder = new TextDecoder();
    let buf = '';
    let gotResult = false;
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      buf += decoder.decode(value, { stream: true });
      const lines = buf.split('\n');
      buf = lines.pop() || '';
      for (const ln of lines) {
        if (!ln.startsWith('data: ')) continue;
        try {
          const obj = JSON.parse(ln.slice(6));
          if (obj.phase) {
            st.textContent = obj.phase;
          } else if (obj.status) {
            gotResult = true;
            st.textContent = `${obj.status.id}: ${obj.status.description}`;
            st.className = 'pill ' + (obj.status.id === 3 ? 'ok' : 'err');
            document.getElementById('meta').textContent = `time=${obj.time}s · wall=${obj.wall_time}s · memory=${obj.memory} KB · exit=${obj.exit_code}`;
            document.getElementById('out').textContent = obj.stdout || '';
            document.getElementById('err').textContent = obj.compile_output || obj.stderr || obj.message || '';
          }
        } catch {}
      }
    }
    if (!gotResult) {
      st.className = 'pill err';
      st.textContent = 'Stream ended unexpectedly';
    }
    refreshMeta();
  } catch (e) {
    st.className = 'pill err';
    st.textContent = 'Error';
    document.getElementById('err').textContent = String(e);
  } finally {
    btn.disabled = false;
  }
};

refreshMeta();
