use crate::app::contract::{Command, CommandError, Reply};

use super::{Core, CoreError};

impl Core {
    #[expect(
        clippy::too_many_lines,
        reason = "single switchboard maps every application Command variant to its engine handler"
    )]
    pub async fn dispatch(&self, cmd: Command) -> Result<Reply, CommandError> {
        let encoded = match cmd {
            Command::Connect { reply } => {
                let info = self.connect().map_err(CoreError::into_command_error)?;
                reply.send(info)
            }
            Command::Submit { actions, reply } => {
                self.submit(actions)
                    .await
                    .map_err(CoreError::into_command_error)?;
                reply.send(())
            }
            Command::FetchRows {
                drafts,
                keys,
                reply,
            } => {
                let rows = self
                    .fetch_rows(drafts, keys)
                    .map_err(CoreError::into_command_error)?;
                reply.send(rows)
            }
            Command::GetBodies { ids, reply } => {
                let bodies = self
                    .get_bodies(&ids)
                    .map_err(CoreError::into_command_error)?;
                reply.send(bodies)
            }
            Command::Autocomplete {
                account,
                query,
                reply,
            } => {
                let items = self
                    .autocomplete(account, &query)
                    .map_err(CoreError::into_command_error)?;
                reply.send(items)
            }
            Command::AddAccount { reply } => {
                let id = self
                    .add_account()
                    .await
                    .map_err(CoreError::into_command_error)?;
                reply.send(id)
            }
            Command::SignInAgain { account, reply } => {
                self.sign_in_again(account)
                    .await
                    .map_err(CoreError::into_command_error)?;
                reply.send(())
            }
            Command::OpenAttachment { attachment, reply } => {
                self.open_attachment(attachment)
                    .await
                    .map_err(CoreError::into_command_error)?;
                reply.send(())
            }
            Command::OpenUrl { url, reply } => {
                self.open_url(&url).map_err(CoreError::into_command_error)?;
                reply.send(())
            }
            Command::Unsubscribe {
                account,
                thread,
                reply,
            } => {
                let res = self
                    .unsubscribe(account, thread)
                    .await
                    .map_err(CoreError::into_command_error)?;
                reply.send(res)
            }
            Command::Block {
                account,
                thread,
                domain,
                reply,
            } => {
                let res = self
                    .block(account, thread, domain)
                    .await
                    .map_err(CoreError::into_command_error)?;
                reply.send(res)
            }
            Command::BlockedSenders { account, reply } => {
                let res = self
                    .blocked_senders(account)
                    .await
                    .map_err(CoreError::into_command_error)?;
                reply.send(res)
            }
            Command::Unblock { account, id, reply } => {
                self.unblock(account, &id)
                    .await
                    .map_err(CoreError::into_command_error)?;
                reply.send(())
            }
            Command::SenderThreads {
                account,
                thread,
                reply,
            } => {
                let res = self
                    .sender_threads(account, thread)
                    .map_err(CoreError::into_command_error)?;
                reply.send(res)
            }
            Command::AddAttachment {
                draft,
                filename,
                mime_type,
                data,
                reply,
            } => {
                let res = self
                    .add_attachment(draft, filename, mime_type, &data)
                    .await
                    .map_err(CoreError::into_command_error)?;
                reply.send(res)
            }
            Command::SnoozeOptions { text, reply } => {
                let choices = self.snooze_options(&text);
                reply.send(choices)
            }
            Command::QuitNow { .. } | Command::PerfReport { .. } => {
                return Err(
                    CoreError::internal("host command reached the engine").into_command_error()
                );
            }
        };
        encoded.map_err(|err| CoreError::internal(err.to_string()).into_command_error())
    }
}
