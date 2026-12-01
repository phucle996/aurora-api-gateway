//! AWS DynamoDB table bootstrap for `api_metering` (`velda_api_metering`).
//!
//! ```text
//!   ensure_table(etp, io_timeout)
//!     └──► DescribeTable(const DESCRIBE_BODY)
//!            └─ ResourceNotFoundException ──► CreateTable(const CREATE_BODY)
//! ```

use std::io::Error;
use std::sync::Arc;
use std::time::Duration;

use aurora_etp::EtpError;
use aurora_etp::EtpInstance;

use crate::ingress::api_metering::providers::dynamodb::sigv4::{
    DynamoDbSigV4Signer, read_http1_response,
};

const DESCRIBE_BODY: &[u8] = br#"{"TableName":"velda_api_metering"}"#;
const CREATE_BODY: &[u8] = br#"{"TableName":"velda_api_metering","AttributeDefinitions":[{"AttributeName":"pk","AttributeType":"S"}],"KeySchema":[{"AttributeName":"pk","KeyType":"HASH"}],"BillingMode":"PAY_PER_REQUEST"}"#;

/// Ensures `velda_api_metering` exists in DynamoDB.
pub async fn ensure_table(etp: &Arc<EtpInstance>, io_timeout: Duration) -> Result<(), EtpError> {
    let mut lease = etp.acquire().await?.into_dynamodb()?;
    let cfg = lease.config().clone();
    let now_unix = aurora_engine::clock::coarse_sec();
    let mut signer = DynamoDbSigV4Signer::new(&cfg);
    let mut creq_buf = Vec::with_capacity(320);
    let mut desc_req = Vec::with_capacity(512);
    signer.write_signed_request(
        b"DynamoDB_20120810.DescribeTable",
        DESCRIBE_BODY,
        now_unix,
        &mut creq_buf,
        &mut desc_req,
    );
    let mut create_req = Vec::with_capacity(768);
    signer.write_signed_request(
        b"DynamoDB_20120810.CreateTable",
        CREATE_BODY,
        now_unix,
        &mut creq_buf,
        &mut create_req,
    );

    let mut resp_buf = Vec::with_capacity(2048);
    let res = tokio::time::timeout(io_timeout, async {
        lease.write_all(&desc_req).await?;
        lease.flush().await?;
        let (st, body) = read_http1_response(&mut lease, &mut resp_buf).await?;
        if (200..300).contains(&st) {
            return Ok(());
        }
        let err_s = String::from_utf8_lossy(&body);
        if !err_s.contains("ResourceNotFoundException") {
            return Err(EtpError::Io(Error::other(format!(
                "DynamoDB DescribeTable HTTP {st}: {err_s}"
            ))));
        }

        lease.write_all(&create_req).await?;
        lease.flush().await?;
        let (cst, cbody) = read_http1_response(&mut lease, &mut resp_buf).await?;
        let cerr = String::from_utf8_lossy(&cbody);
        if (200..300).contains(&cst) || cerr.contains("ResourceInUseException") {
            Ok(())
        } else {
            Err(EtpError::Io(Error::other(format!(
                "DynamoDB CreateTable HTTP {cst}: {cerr}"
            ))))
        }
    })
    .await;

    match res {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            lease.recreate_in_background();
            Err(e)
        }
        Err(_) => {
            lease.recreate_in_background();
            Err(EtpError::Timeout {
                id: etp.id.clone(),
                timeout_ms: u64::try_from(io_timeout.as_millis()).unwrap_or(u64::MAX),
            })
        }
    }
}
