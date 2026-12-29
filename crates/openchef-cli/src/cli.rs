//! The command tree (`docs/architecture.md` §12.1).

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

/// Orchestrate AI coding agents across your subscriptions.
///
/// OpenChef plans work, hands each step to the best available coding agent (Claude
/// Code, Codex, Antigravity, OpenCode, Cursor CLI, or an ACP agent such as Qwen Code),
/// verifies the result itself, and fails over to another subscription when one runs
/// out of quota.
#[derive(Debug, Parser)]
#[command(name = "openchef", version, disable_help_subcommand = true)]
pub(crate) struct Cli {
    /// The OpenChef home directory.
    #[arg(
        long,
        global = true,
        value_name = "DIR",
        help = "OpenChef home directory (default: $OPENCHEF_HOME or ~/.openchef)"
    )]
    pub(crate) home: Option<PathBuf>,
    /// The folder the TUI's new tasks run in (default: the current directory).
    #[arg(long, value_name = "DIR")]
    pub(crate) dir: Option<PathBuf>,
    /// Reopen this folder's last conversation with Chef in the TUI.
    #[arg(short = 'c', long = "continue")]
    pub(crate) continue_last: bool,
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Print version information.
    Version {
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check installed agent CLIs, logins and configuration.
    ///
    /// Reports which agent CLIs (claude, codex, agy, opencode, cursor-agent) are installed, their versions and
    /// login state, and whether the configuration is valid. Exits non-zero when no
    /// agent CLI is usable or the configuration is invalid.
    Doctor {
        /// Print as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Detect installed agent CLIs and write the configuration.
    ///
    /// Writes one pool per subscription and agents and routing for the CLIs that are
    /// usable. Use --plan to record your subscription tier, e.g. --plan claude=max.
    Init(InitArgs),
    /// Start, stop or inspect the background daemon.
    ///
    /// The daemon runs every agent session. It starts automatically when a task needs
    /// it; these commands control it directly.
    Daemon {
        #[command(subcommand)]
        command: DaemonCommand,
    },
    /// Show a pipeline's plan, or approve, edit or reject it.
    Plan(PlanArgs),
    /// List tasks, or show one task's steps and attempts.
    Status(StatusArgs),
    /// Show a task's events; -f follows them live.
    Logs(LogsArgs),
    /// Cancel a task and stop its agent.
    Cancel(TaskArgs),
    /// Retry a task that needs attention or waits for quota.
    Retry(TaskArgs),
    /// Bring a done task's branch into the branch it began on.
    ///
    /// The branch you had open when the work began, also when another one is open now
    /// (your files then stay as they are); the open one when that branch is gone.
    /// Fast-forwards when it can, else makes a merge commit. Refuses staged changes and
    /// uncommitted changes to the files the task changed; a conflict is aborted and its files listed, leaving your branch as it was.
    Merge(TaskArgs),
    /// Put a folder back as it was before a task.
    ///
    /// For tasks run in a folder that is not a git repository: files the task changed
    /// are restored, with the permissions they had, and files it added removed. Files
    /// .gitignore ignores and OpenChef's default excludes (dependencies, caches, build
    /// output) are not tracked, so they are left as they are. Owners,
    /// timestamps, Windows ACLs, alternate data streams and hard links are not restored.
    /// Refuses while the task runs, or when the folder changed since the task.
    Undo(TaskArgs),
    /// Show what a task changed, as a patch.
    ///
    /// The commits of its finished steps, whether or not they are merged. Nothing is
    /// printed when the task changed no file.
    Diff(TaskArgs),
    /// Show what a task did: steps, failovers, approvals, deferred items, assumptions.
    ///
    /// The report an unattended task leaves for your return (an OS notification
    /// names it): steps and their verification, failovers and quota waits, requests
    /// OpenChef approved, deferred items, assumptions agents made while you were away,
    /// review findings and how to merge.
    Report(ReportArgs),
    /// List requests and questions waiting for you.
    ///
    /// Lists what agents are waiting for: permission requests (answer with `openchef
    /// approve <id>` or `openchef deny <id>`) and questions (`openchef answer <id>
    /// <text>`). Unanswered requests are denied after 15 minutes.
    Approvals(ApprovalsArgs),
    /// List what was deferred while you were away, then approve or reject each.
    ///
    /// While you are away (`openchef away on`) no task waits for you: critical requests
    /// (network, installs, paths outside the workspace, …) are refused to the agent and
    /// kept here. `openchef deferred approve <id>` lets the agent that asked finish that
    /// part once its task has stopped: the step is verified again and the work
    /// committed. `openchef deferred reject <id> [reason]` closes one.
    Deferred(DeferredArgs),
    /// Allow a waiting request.
    Approve(DecideArgs),
    /// Deny a waiting request, optionally telling the agent why.
    Deny(DenyArgs),
    /// Answer an agent's question.
    Answer(AnswerArgs),
    /// Show each pool's quota windows, health and resets.
    ///
    /// Shows what OpenChef knows about each pool's rate-limit windows, from the agents'
    /// own streams and from usage probes. --refresh probes now (at most every 30
    /// seconds). A probe asks the CLI itself, which spends no tokens; `openchef quota
    /// probes off` stops them.
    Quota(QuotaArgs),
    /// The projects OpenChef knows, or the ones a text names.
    ///
    /// Without TEXT, lists the folders tasks ran in or you talked to Chef about, most recent first. With TEXT, shows
    /// the projects it names, from that memory and from the project folders on disk
    /// ([workspace] roots in config.toml), best first.
    Projects(ProjectsArgs),
    /// Chef, the agent that supervises the others.
    ///
    /// Shows Chef's state, agent and last note. Chef is never off (D-062): when its
    /// agent cannot go on, a successor takes over or Chef says when it continues.
    Chef(ChefArgs),
    /// Shows what Chef learned, forgets it, or turns the memory on or off.
    ///
    /// Lessons that finished tasks left about their projects, how the agents did, and what
    /// you answered to requests. They are hints for Chef and the planners and allow
    /// nothing by themselves. All of it stays on this computer.
    Memory(MemoryArgs),
    /// Tell OpenChef you are away, or back (D-079).
    ///
    /// While you are away no task waits for you: Chef decides what would have asked
    /// you, what stays yours (`sudo`, your own ask rules, …) is refused and kept, and
    /// questions are answered "the user is away". It reaches tasks already running.
    /// New tasks start in the OS sandbox unless --no-sandbox. Without on/off, shows it.
    Away(AwayArgs),
    /// Remove what finished tasks left behind (#252).
    ///
    /// Done, failed and cancelled tasks older than `[retention] days` (30 unless set;
    /// 0 keeps everything) lose their worktrees, event logs and table rows; their task
    /// and steps stay for history and `openchef report`. A worktree whose work is not
    /// merged is kept. The daemon does this once a day; --dry-run only shows it.
    Gc(GcArgs),
    /// Say something to Chef and print its answer.
    ///
    /// Continues the current folder's latest conversation (a new one if it has none),
    /// the one the TUI shows. Prints what Chef says until its turn ends; --json prints
    /// its last message. Ctrl-C stops waiting; Chef still answers there.
    Chat(ChatArgs),
    /// MCP servers OpenChef gives its agents (started by the agents' CLIs).
    #[command(hide = true)]
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Not built yet.
    #[command(external_subcommand)]
    Pending(Vec<String>),
}

#[derive(Debug, Default, clap::Args)]
pub(crate) struct InitArgs {
    /// Overwrite an existing configuration.
    #[arg(long)]
    pub(crate) force: bool,
    /// Print the configuration instead of writing it.
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// Subscription tier per runtime, e.g. claude=max (repeatable).
    #[arg(long = "plan", value_name = "RUNTIME=TIER")]
    pub(crate) plans: Vec<String>,
    /// Ask your CLIs how much of each plan is left (on when omitted).
    #[arg(long, value_enum, value_name = "ON|OFF")]
    pub(crate) quota_probes: Option<OnOff>,
    /// Whether agents ask before doing more than reading (asked when omitted).
    #[arg(long, value_enum, value_name = "ASK|NEVER")]
    pub(crate) approvals: Option<Approvals>,
}

/// `init --approvals`: ask as Claude Code does, or never ask (D-056).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Approvals {
    /// Ask before file changes and commands that do more than read.
    Ask,
    /// Never ask: agents do anything the deny rules do not refuse.
    Never,
}

#[derive(Debug, Subcommand)]
pub(crate) enum DaemonCommand {
    /// Run the daemon in the foreground (what `daemon start` launches).
    #[command(hide = true)]
    Run,
    /// Start the daemon in the background.
    Start(JsonFlag),
    /// Stop the daemon; running tasks resume on next start.
    Stop(JsonFlag),
    /// Show whether the daemon is running (exit status 3 when it is not).
    Status(JsonFlag),
}

#[derive(Debug, clap::Args)]
pub(crate) struct ProjectsArgs {
    /// A project's name or a request naming it.
    #[arg(value_name = "TEXT")]
    pub(crate) text: Vec<String>,
    /// Print as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct QuotaArgs {
    #[command(subcommand)]
    pub(crate) command: Option<QuotaCommand>,
    /// Probe the providers now.
    #[arg(long)]
    pub(crate) refresh: bool,
    /// Print as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum QuotaCommand {
    /// Turn the usage probes on or off (kept across restarts).
    Probes {
        /// On or off.
        #[arg(value_enum)]
        state: OnOff,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum McpCommand {
    /// Serve the `ask_user` tool on stdin/stdout for one task's agent.
    AskUser(AskUserArgs),
    /// Serve Chef's tools on stdin/stdout for Chef's session (D-046).
    Chef,
    /// The hook after Chef's last words: tells Claude Code whether the turn ends (D-156).
    TurnEnds,
}

#[derive(Debug, clap::Args)]
pub(crate) struct AskUserArgs {
    /// The task the agent works on.
    #[arg(long, required = true)]
    pub(crate) task: String,
    /// The agent's name.
    #[arg(long, required = true)]
    pub(crate) agent: String,
}

#[derive(Debug, clap::Args)]
pub(crate) struct JsonFlag {
    /// Print the result as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(crate) struct PlanArgs {
    #[command(subcommand)]
    pub(crate) command: Option<PlanCommand>,
    /// The task id.
    pub(crate) task: Option<String>,
    /// Print the plan as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum PlanCommand {
    /// Approve the plan: its steps run.
    Approve {
        /// The task id.
        task: String,
    },
    /// Reject the plan, cancelling the task.
    Reject {
        /// The task id.
        task: String,
        /// Why, for the record.
        #[arg(num_args = 0.., value_name = "REASON")]
        reason: Vec<String>,
    },
    /// Edit the plan as JSON in $VISUAL or $EDITOR, or replace it from a file.
    Edit {
        /// The task id.
        task: String,
        /// Read the new plan from this JSON file instead of opening an editor.
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,
    },
}

#[derive(Debug, clap::Args)]
pub(crate) struct StatusArgs {
    /// A task id; without one, tasks are listed.
    pub(crate) task: Option<String>,
    /// Include finished tasks.
    #[arg(long)]
    pub(crate) all: bool,
    /// Show at most this many tasks.
    #[arg(long, default_value_t = 20)]
    pub(crate) limit: u32,
    /// Print as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct LogsArgs {
    /// The task id.
    pub(crate) task: String,
    /// Keep following new events.
    #[arg(short, long)]
    pub(crate) follow: bool,
    /// Print events as JSON lines.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct TaskArgs {
    /// The task id.
    pub(crate) task: String,
    /// Print the task as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct ReportArgs {
    /// The task id.
    pub(crate) task: String,
    /// Print the report as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct ApprovalsArgs {
    /// Include settled requests.
    #[arg(long)]
    pub(crate) all: bool,
    /// Only this task's requests.
    #[arg(long, value_name = "TASK")]
    pub(crate) task: Option<String>,
    /// Show at most this many requests.
    #[arg(long, default_value_t = 50)]
    pub(crate) limit: u32,
    /// Print as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct DeferredArgs {
    #[command(subcommand)]
    pub(crate) action: Option<DeferredAction>,
    /// Only this task's deferred requests.
    #[arg(long, value_name = "TASK")]
    pub(crate) task: Option<String>,
    /// Print as JSON.
    #[arg(long, global = true)]
    pub(crate) json: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum DeferredAction {
    /// Approve a deferred request: the agent that asked finishes it, the step is
    /// verified again and the work committed. Only after its task has stopped.
    Approve {
        /// The request id from `openchef deferred`.
        id: String,
    },
    /// Reject a deferred request, optionally saying why.
    Reject {
        /// The request id from `openchef deferred`.
        id: String,
        /// Why (kept for the report).
        reason: Vec<String>,
    },
}

#[derive(Debug, clap::Args)]
pub(crate) struct DecideArgs {
    /// The request id shown by `openchef approvals`.
    pub(crate) id: String,
    /// Print the request as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct DenyArgs {
    /// The request id shown by `openchef approvals`.
    pub(crate) id: String,
    /// What to tell the agent.
    #[arg(value_name = "MESSAGE")]
    pub(crate) message: Vec<String>,
    /// Print the request as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct AnswerArgs {
    /// The question id shown by `openchef approvals`.
    pub(crate) id: String,
    /// The answer.
    #[arg(required = true, num_args = 1.., value_name = "TEXT")]
    pub(crate) text: Vec<String>,
    /// Print the request as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct ChatArgs {
    /// What to say.
    #[arg(required = true, num_args = 1..)]
    pub(crate) text: Vec<String>,
    /// Print Chef's answer as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct AwayArgs {
    /// on: you are leaving; off: you are back.
    pub(crate) state: Option<OnOff>,
    /// While away, start new tasks without the OS sandbox.
    #[arg(long)]
    pub(crate) no_sandbox: bool,
    /// Print as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct GcArgs {
    /// Only show what would be removed.
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// Print as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct ChefArgs {
    /// Print as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct MemoryArgs {
    #[command(subcommand)]
    pub(crate) command: Option<MemoryCommand>,
    /// Print as JSON.
    #[arg(long, global = true)]
    pub(crate) json: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum MemoryCommand {
    /// Shows everything it holds (the default).
    List,
    /// Forgets one lesson, or everything with --all.
    Forget(MemoryForgetArgs),
    /// Turns the memory on.
    On,
    /// Turns it off: nothing is written or read; what it holds stays.
    Off,
}

#[derive(Debug, clap::Args)]
#[group(required = true, multiple = false)]
pub(crate) struct MemoryForgetArgs {
    /// The lesson's number.
    pub(crate) id: Option<i64>,
    /// Every lesson, how the agents did and what you answered so far.
    #[arg(long)]
    pub(crate) all: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum OnOff {
    On,
    Off,
}

/// Commands of §12.1 that later milestones build, and the milestone that does.
pub(crate) const PENDING: &[(&str, &str)] = &[("attach", "R3")];
