/// Arguments for AI agent setup commands.
#[derive(Debug, clap::Parser)]
pub struct Platform {
    /// Running `but agent` with no subcommand runs the setup wizard.
    #[clap(subcommand)]
    pub cmd: Option<Subcommands>,
}

#[derive(Debug, clap::Subcommand)]
pub enum Subcommands {
    /// Configure GitButler skills and workflow instructions for coding agents.
    ///
    /// Starts an interactive wizard that generates GitButler workflow steering,
    /// installs selected agent skills, and optionally writes the generated
    /// steering into agent instruction files.
    ///
    /// ## Examples
    ///
    /// Start the setup wizard:
    ///
    /// ```text
    /// but agent setup
    /// ```
    ///
    /// Print the default steering text without modifying files:
    ///
    /// ```text
    /// but agent setup --print
    /// ```
    #[cfg_attr(feature = "raw-clap-docs", clap(verbatim_doc_comment))]
    Setup {
        /// Print the default generated steering text without prompting or modifying files.
        #[clap(long)]
        print: bool,
        /// Install discovery stubs that point agents at `but skill` instead of
        /// the full skill files. Team-internal while the approach is evaluated.
        #[clap(long, hide = true)]
        stub: bool,
    },
    /// Remove GitButler skills and workflow instructions from coding agents.
    ///
    /// Deletes every GitButler skill folder that `but agent setup` or
    /// `but skill install` created, in your home directory and in the current
    /// repository, and removes the GitButler section from agent instruction
    /// files such as `~/.codex/AGENTS.md`, `~/.claude/rules/gitbutler.md`, or a
    /// repository's `AGENTS.md`. Text outside the GitButler section is kept,
    /// and a file left empty is deleted.
    ///
    /// In a terminal, it lists what it found and asks before removing it.
    /// Otherwise it removes what it found and lists it.
    ///
    /// ## Examples
    ///
    /// Remove GitButler from your coding agents:
    ///
    /// ```text
    /// but agent uninstall
    /// ```
    #[cfg_attr(feature = "raw-clap-docs", clap(verbatim_doc_comment))]
    Uninstall,
    /// Announce this agent session so a running GitButler app shows it as connected.
    ///
    /// `but` announces the session on its own whenever a coding agent runs it. Run `hello`
    /// from a session hook that starts before the agent runs any `but` command, passing
    /// `--tty` and `--pid` when the hook runs outside the agent's terminal. Announcing the
    /// same session again refreshes it and keeps when it started.
    ///
    /// ## Examples
    ///
    /// Announce the agent detecting this command:
    ///
    /// ```text
    /// but agent hello
    /// ```
    ///
    /// Announce a session a multiplexer hook knows about:
    ///
    /// ```text
    /// but agent hello --tty /dev/ttys004 --pid 4821
    /// ```
    #[cfg_attr(feature = "raw-clap-docs", clap(verbatim_doc_comment))]
    Hello {
        /// The harness, like `claude-code`. Detected from the environment when omitted.
        #[clap(long)]
        agent: Option<String>,
        /// A stable id for the session. Defaults to the harness and the terminal, as `but`
        /// announces it on its own.
        #[clap(long)]
        session: Option<String>,
        /// The terminal the session runs in, like `/dev/ttys004`.
        #[clap(long)]
        tty: Option<String>,
        /// The agent's process id, so the connection ends when it exits.
        #[clap(long)]
        pid: Option<u32>,
    },
    /// Withdraw this agent session's connection from the GitButler app.
    ///
    /// ## Examples
    ///
    /// Withdraw the session detecting this command:
    ///
    /// ```text
    /// but agent bye
    /// ```
    ///
    /// Withdraw a session by the id `but agent hello` printed:
    ///
    /// ```text
    /// but agent bye --session claude-code@/dev/ttys004
    /// ```
    #[cfg_attr(feature = "raw-clap-docs", clap(verbatim_doc_comment))]
    Bye {
        /// The session id to withdraw. Defaults to the one this process would announce.
        #[clap(long)]
        session: Option<String>,
    },
    /// List the agent sessions connected to GitButler, and whether the app has acknowledged
    /// them.
    ///
    /// ## Examples
    ///
    /// List connected agent sessions:
    ///
    /// ```text
    /// but agent status
    /// ```
    #[cfg_attr(feature = "raw-clap-docs", clap(verbatim_doc_comment))]
    Status,
}
