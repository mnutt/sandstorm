use super::{rpc_error, write_start, Backend, Connection, Error};
use crate::{repository::GrainStart, sandstorm_capnp::util_capnp::handle};

pub(crate) struct CreationHold {
    connection: Connection,
    _hold: handle::Client,
}

impl Backend {
    pub(crate) async fn try_hold_creation(
        &self,
        grain: &str,
    ) -> Result<Option<CreationHold>, Error> {
        let mut connection = self.connect().await?;
        let mut request = connection.client.try_hold_grain_creation_request();
        request.get().set_grain_id(grain);
        let response = connection
            .run("hold grain creation", request.send().promise)
            .await?;
        let result = response.get().map_err(rpc_error("hold grain creation"))?;
        if !result.has_hold() {
            return Ok(None);
        }
        let hold = result
            .get_hold()
            .map_err(rpc_error("hold grain creation"))?;
        Ok(Some(CreationHold {
            connection,
            _hold: hold,
        }))
    }
}

impl CreationHold {
    // A backend restart loses the guard and disconnects this same RPC connection.
    // A delayed first start can never be sent on a replacement connection.
    pub(crate) async fn first_start(&mut self, launch: &GrainStart) -> Result<(), Error> {
        let mut request = self.connection.client.start_grain_request();
        write_start(launch, true, request.get()).map_err(rpc_error("encode new grain command"))?;
        let response = self
            .connection
            .run("create grain", request.send().promise)
            .await?;
        response
            .get()
            .and_then(|r| r.get_supervisor())
            .map_err(rpc_error("create grain"))?;
        Ok(())
    }
}
