use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::host::{
        self, AffinityLookupRequest, AffinityLookupResult, StateDeleteRequest, StateDeleteResult,
        StateGetRequest, StateGetResult, StatePutRequest, StatePutResult,
    },
    client::{HostClient, SessionError},
};
use serde::{Serialize, de::DeserializeOwned};
#[cfg(test)]
use serde_json::Value;

pub trait PolicyStore {
    async fn get<T: DeserializeOwned>(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<Option<T>, PluginFault> {
        Ok(self.read(namespace, key).await?.0)
    }
    async fn read<T: DeserializeOwned>(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<(Option<T>, Option<u64>), PluginFault>;
    async fn save(
        &self,
        namespace: &str,
        key: &str,
        value: &impl Serialize,
        version: Option<u64>,
    ) -> Result<u64, PluginFault> {
        self.put(StatePutRequest {
            namespace: namespace.into(),
            key: key.into(),
            value: serde_json::to_value(value).map_err(invalid)?,
            expected_version: version,
        })
        .await
    }
    async fn put(&self, request: StatePutRequest) -> Result<u64, PluginFault>;
    async fn delete(&self, request: StateDeleteRequest) -> Result<bool, PluginFault>;
    async fn affinity(&self, provider: &str, key: &str) -> Result<Option<String>, PluginFault>;
}

fn invalid(error: serde_json::Error) -> PluginFault {
    PluginFault::new(ErrorCode::InvalidInput, error.to_string())
}

pub async fn metadata<T: DeserializeOwned>(
    host: &HostClient,
    method: &str,
    request: impl Serialize,
) -> Result<T, PluginFault> {
    let reply = host
        .call(
            method,
            serde_json::to_value(request).map_err(invalid)?,
            vec![],
        )
        .await
        .map_err(SessionError::into_plugin_fault)?;
    serde_json::from_value(reply.result).map_err(invalid)
}

impl PolicyStore for HostClient {
    async fn read<T: DeserializeOwned>(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<(Option<T>, Option<u64>), PluginFault> {
        let result: StateGetResult = metadata(
            self,
            host::STATE_GET,
            StateGetRequest {
                namespace: namespace.into(),
                key: key.into(),
            },
        )
        .await?;
        match result.record {
            Some(r) => Ok((
                Some(serde_json::from_value(r.value).map_err(invalid)?),
                Some(r.version),
            )),
            None => Ok((None, None)),
        }
    }

    async fn put(&self, request: StatePutRequest) -> Result<u64, PluginFault> {
        let result: StatePutResult = metadata(self, host::STATE_PUT, request).await?;
        Ok(result.version)
    }

    async fn delete(&self, request: StateDeleteRequest) -> Result<bool, PluginFault> {
        let result: StateDeleteResult = metadata(self, host::STATE_DELETE, request).await?;
        Ok(result.deleted)
    }

    async fn affinity(&self, provider: &str, key: &str) -> Result<Option<String>, PluginFault> {
        let result: AffinityLookupResult = metadata(
            self,
            host::AFFINITY_LOOKUP,
            AffinityLookupRequest {
                provider: provider.into(),
                key: key.into(),
            },
        )
        .await?;
        Ok(result.account_id)
    }
}

#[cfg(test)]
#[derive(Default)]
pub struct MemoryStore {
    pub records: std::cell::RefCell<std::collections::BTreeMap<(String, String), (Value, u64)>>,
    pub affinity: Option<String>,
    pub reject_journal: std::cell::Cell<bool>,
}

#[cfg(test)]
impl PolicyStore for MemoryStore {
    async fn read<T: DeserializeOwned>(
        &self,
        namespace: &str,
        key: &str,
    ) -> Result<(Option<T>, Option<u64>), PluginFault> {
        match self.records.borrow().get(&(namespace.into(), key.into())) {
            Some((v, n)) => Ok((
                Some(serde_json::from_value(v.clone()).map_err(invalid)?),
                Some(*n),
            )),
            None => Ok((None, None)),
        }
    }

    async fn put(&self, request: StatePutRequest) -> Result<u64, PluginFault> {
        if serde_json::to_vec(&request.value).unwrap().len() > 262_144
            || (self.reject_journal.get() && request.key.starts_with("usage."))
        {
            return Err(PluginFault::new(
                ErrorCode::Capacity,
                "state quota is exhausted",
            ));
        }
        let mut records = self.records.borrow_mut();
        let key = (request.namespace, request.key);
        let current = records.get(&key).map(|(_, version)| *version);
        if current != request.expected_version {
            return Err(PluginFault::new(
                ErrorCode::Conflict,
                "state version conflict",
            ));
        }
        let version = current.map_or(1, |v| v + 1);
        records.insert(key, (request.value, version));
        Ok(version)
    }

    async fn delete(&self, request: StateDeleteRequest) -> Result<bool, PluginFault> {
        let mut records = self.records.borrow_mut();
        let key = (request.namespace, request.key);
        let current = records.get(&key).map(|(_, version)| *version);
        if current != Some(request.expected_version) {
            return Err(PluginFault::new(
                ErrorCode::Conflict,
                "state version conflict",
            ));
        }
        records.remove(&key);
        Ok(true)
    }

    async fn affinity(&self, _: &str, _: &str) -> Result<Option<String>, PluginFault> {
        Ok(self.affinity.clone())
    }
}
