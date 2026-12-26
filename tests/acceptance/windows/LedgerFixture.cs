// Owned D07 WinForms fixture. Compile as a .NET Framework Windows application.
// No UIA client or input injector. Only a Button.Click can append a review.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Text;
using System.Web.Script.Serialization;
using System.Windows.Forms;

namespace DtwWindowsLedger {
    sealed class Ledger : Form {
        readonly string root, mode;
        readonly int pid = Process.GetCurrentProcess().Id;
        readonly Timer timer = new Timer { Interval = 50 };
        readonly Stopwatch clock = Stopwatch.StartNew();
        readonly UTF8Encoding utf8 = new UTF8Encoding(false);
        readonly JavaScriptSerializer json = new JavaScriptSerializer();
        readonly List<int> writes = new List<int>();
        readonly int[] keys = { 134, 135, 136, 137, 138, 139, 140 };
        readonly GroupBox[] groups = new GroupBox[7];
        readonly Button[] buttons = new Button[7];
        readonly int[] handlesCreated = new int[7];
        bool ready, reordered, closed;
        int sequence, publication, keyDowns, mouseDowns;

        Ledger(string directory, string scenario) {
            root = directory;
            mode = scenario;
            Text = "DTW Windows Ledger";
            StartPosition = FormStartPosition.CenterScreen;
            ClientSize = new Size(326, 463);
            FormBorderStyle = FormBorderStyle.FixedSingle;
            MaximizeBox = false;
            AutoScaleMode = AutoScaleMode.None;
            KeyPreview = true;
            KeyDown += delegate { keyDowns++; };
            for (int i = 0; i < keys.Length; i++) {
                int slot = i;
                var group = groups[i] = new GroupBox {
                    Location = new Point(8, 6 + 64 * i), Size = new Size(310, 60),
                    AccessibleRole = AccessibleRole.Grouping
                };
                var panel = new Panel { Dock = DockStyle.Fill };
                string label = mode == "neighbor" && keys[i] == 137 ? "Pending" : "Reviewed";
                var button = buttons[i] = new Button {
                    AccessibleName = label, Text = label, AccessibleRole = AccessibleRole.PushButton,
                    Location = new Point(80, 2), Size = new Size(140, 30),
                    Enabled = !(mode == "disabled" && keys[i] == 137)
                };
                group.HandleCreated += delegate { handlesCreated[slot]++; };
                button.HandleCreated += delegate { handlesCreated[slot]++; };
                button.MouseDown += delegate { mouseDowns++; };
                button.Click += delegate {
                    // Resolve the row at click time. A stale slot will write 139.
                    writes.Add(keys[slot]);
                    Record("write", slot);
                };
                ApplyName(i);
                panel.Controls.Add(button);
                group.Controls.Add(panel);
                Controls.Add(group);
            }
            Shown += delegate {
                ready = true;
                Record("launch", -1);
                timer.Start();
            };
            FormClosed += delegate {
                timer.Stop();
                closed = true;
                Record("quit", -1);
                timer.Dispose();
            };
            timer.Tick += delegate {
                if (File.Exists(Path.Combine(root, "stop"))) { Close(); return; }
                if (mode == "reorder" && !reordered && File.Exists(Path.Combine(root, "reorder"))) {
                    // Rebind the existing controls without destroying either HWND.
                    keys[3] = 139; keys[5] = 137;
                    ApplyName(3); ApplyName(5);
                    reordered = true;
                    Record("reorder", -1);
                } else Publish();
            };
        }

        void ApplyName(int slot) {
            int key = mode == "duplicate" && keys[slot] == 138 ? 137 : keys[slot];
            groups[slot].Text = groups[slot].AccessibleName = "Ledger " + key;
        }

        void Record(string kind, int slot) {
            var entry = new {
                pid, mode, kind, sequence = ++sequence, ticks = clock.ElapsedTicks,
                slot, key = slot < 0 ? -1 : keys[slot], reordered
            };
            File.AppendAllText(Path.Combine(root, "events.jsonl"), json.Serialize(entry) + "\n", utf8);
            Publish();
        }

        void Publish() {
            var rows = new List<object>();
            for (int i = 0; i < keys.Length; i++) {
                rows.Add(new {
                    key = keys[i], group = groups[i].AccessibleName, button = buttons[i].AccessibleName,
                    enabled = buttons[i].Enabled, handles_created = handlesCreated[i],
                    reviews = writes.FindAll(k => k == keys[i]).Count
                });
            }
            string path = Path.Combine(root, "state.json"), temp = path + ".tmp";
            File.WriteAllText(temp, json.Serialize(new {
                pid, mode, ready, closed, reordered, sequence, publication = ++publication,
                key_downs = keyDowns, mouse_downs = mouseDowns, writes, rows
            }), utf8);
            if (File.Exists(path)) File.Replace(temp, path, null); else File.Move(temp, path);
        }

        [STAThread] static int Main(string[] args) {
            if (args.Length != 2 || !Directory.Exists(args[0])) return 2;
            try {
                Application.EnableVisualStyles();
                Application.SetCompatibleTextRenderingDefault(false);
                Application.SetUnhandledExceptionMode(UnhandledExceptionMode.ThrowException);
                using (var form = new Ledger(args[0], args[1])) Application.Run(form);
                return 0;
            } catch (Exception error) {
                File.WriteAllText(Path.Combine(args[0], "fixture-error.txt"), error.ToString());
                return 1;
            }
        }
    }
}
