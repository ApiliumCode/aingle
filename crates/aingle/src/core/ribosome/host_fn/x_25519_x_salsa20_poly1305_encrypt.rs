// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use crate::core::ribosome::CallContext;
use crate::core::ribosome::RibosomeT;
use aingle_keystore::keystore_actor::KeystoreSenderExt;
use aingle_types::prelude::*;
use aingle_wasmer_host::prelude::WasmError;
use std::sync::Arc;

pub fn x_25519_x_salsa20_poly1305_encrypt(
    _ribosome: Arc<impl RibosomeT>,
    call_context: Arc<CallContext>,
    input: X25519XSalsa20Poly1305Encrypt,
) -> Result<XSalsa20Poly1305EncryptedData, WasmError> {
    tokio_helper::block_forever_on(async move {
        call_context
            .host_access
            .keystore()
            .x_25519_x_salsa20_poly1305_encrypt(input)
            .await
    })
    .map_err(|keystore_error| WasmError::Host(keystore_error.to_string()))
}

#[cfg(test)]
#[cfg(feature = "slow_tests")]
pub mod wasm_test {

    use crate::fixt::ZomeCallHostAccessFixturator;
    use ::ai_fixt::prelude::*;
    use adk::prelude::*;
    use aingle_state::host_fn_workspace::HostFnWorkspace;
    use aingle_wasm_test_utils::TestWasm;

    #[tokio::test(flavor = "multi_thread")]
    async fn invoke_import_x_25519_x_salsa20_poly1305_encrypt_test() {
        let test_env = aingle_state::test_utils::test_cell_env();
        let test_cache = aingle_state::test_utils::test_cache_env();
        let env = test_env.env();
        let author = fake_agent_pubkey_1();
        crate::test_utils::fake_genesis(env.clone()).await.unwrap();
        let workspace = HostFnWorkspace::new(env.clone(), test_cache.env(), author)
            .await
            .unwrap();

        let mut host_access = fixt!(ZomeCallHostAccess);
        host_access.workspace = workspace;
        let alice: X25519PubKey = crate::call_test_ribosome!(
            host_access,
            TestWasm::XSalsa20Poly1305,
            "create_x25519_keypair",
            ()
        );
        assert_eq!(
            &alice.as_ref(),
            &[
                165, 160, 24, 200, 199, 45, 169, 0, 86, 203, 8, 4, 229, 94, 79, 33, 118, 92, 45,
                227, 59, 12, 41, 225, 12, 162, 80, 138, 239, 144, 99, 16
            ]
        );
        let bob: X25519PubKey = crate::call_test_ribosome!(
            host_access,
            TestWasm::XSalsa20Poly1305,
            "create_x25519_keypair",
            ()
        );
        assert_eq!(
            &bob.as_ref(),
            &[
                39, 98, 158, 1, 108, 121, 94, 19, 46, 94, 140, 137, 36, 49, 25, 57, 45, 185, 72,
                115, 137, 101, 203, 192, 56, 91, 253, 47, 127, 249, 114, 31
            ],
        );
        let carol: X25519PubKey = crate::call_test_ribosome!(
            host_access,
            TestWasm::XSalsa20Poly1305,
            "create_x25519_keypair",
            ()
        );
        assert_eq!(
            &carol.as_ref(),
            &[
                170, 124, 184, 175, 199, 205, 218, 142, 149, 104, 195, 107, 103, 153, 77, 191, 219,
                85, 192, 56, 174, 244, 61, 67, 123, 94, 201, 149, 45, 100, 175, 88
            ],
        );

        let data = XSalsa20Poly1305Data::from(vec![1, 2, 3, 4]);

        let encrypt_input =
            X25519XSalsa20Poly1305Encrypt::new(alice.clone(), bob.clone(), data.clone());

        let encrypt_output: XSalsa20Poly1305EncryptedData = crate::call_test_ribosome!(
            host_access,
            TestWasm::XSalsa20Poly1305,
            "x_25519_x_salsa20_poly1305_encrypt",
            encrypt_input
        );

        let decrypt_input =
            aingle_zome_types::x_salsa20_poly1305::X25519XSalsa20Poly1305Decrypt::new(
                bob.clone(),
                alice.clone(),
                encrypt_output.clone(),
            );

        let decrypt_output: Option<XSalsa20Poly1305Data> = crate::call_test_ribosome!(
            host_access,
            TestWasm::XSalsa20Poly1305,
            "x_25519_x_salsa20_poly1305_decrypt",
            decrypt_input
        );

        assert_eq!(decrypt_output, Some(data.clone()),);

        let bad_decrypt_input =
            aingle_zome_types::x_salsa20_poly1305::X25519XSalsa20Poly1305Decrypt::new(
                carol.clone(),
                alice.clone(),
                encrypt_output,
            );
        let bad_decrypt_output: Option<XSalsa20Poly1305Data> = crate::call_test_ribosome!(
            host_access,
            TestWasm::XSalsa20Poly1305,
            "x_25519_x_salsa20_poly1305_decrypt",
            bad_decrypt_input
        );

        assert_eq!(bad_decrypt_output, None,);
    }
}
