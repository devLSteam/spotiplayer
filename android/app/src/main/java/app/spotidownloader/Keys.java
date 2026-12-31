package app.spotidownloader;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyPermanentlyInvalidatedException;
import android.security.keystore.KeyProperties;
import java.security.Key;
import java.security.KeyStore;
import java.util.Arrays;
import javax.crypto.AEADBadTagException;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.spec.GCMParameterSpec;

/** Seals the sign-ins with a key that never leaves the Keystore. */
final class Keys {
    private static final String STORE = "AndroidKeyStore";
    private static final String NAME = "sign-ins";
    private static final String CIPHER = "AES/GCM/NoPadding";
    private static final int NONCE = 12;
    private static final int TAG_BITS = 128;

    private Keys() {}

    private static Key find() throws Exception {
        KeyStore store = KeyStore.getInstance(STORE);
        store.load(null);
        return store.getKey(NAME, null);
    }

    static synchronized byte[] seal(byte[] plain) throws Exception {
        Key key = find();
        if (key == null) {
            KeyGenerator generator =
                    KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE);
            int purposes = KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT;
            generator.init(new KeyGenParameterSpec.Builder(NAME, purposes)
                    .setKeySize(256)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .build());
            key = generator.generateKey();
        }
        Cipher cipher = Cipher.getInstance(CIPHER);
        // The Keystore insists on choosing the nonce.
        cipher.init(Cipher.ENCRYPT_MODE, key);
        byte[] nonce = cipher.getIV();
        byte[] sealed = cipher.doFinal(plain);
        byte[] all = Arrays.copyOf(nonce, NONCE + sealed.length);
        System.arraycopy(sealed, 0, all, NONCE, sealed.length);
        return all;
    }

    /** Null if it can never be opened again; other errors may pass. */
    static synchronized byte[] open(byte[] all) throws Exception {
        Key key = find();
        if (key == null || all.length < NONCE) {
            return null;
        }
        try {
            Cipher cipher = Cipher.getInstance(CIPHER);
            cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(TAG_BITS, all, 0, NONCE));
            return cipher.doFinal(all, NONCE, all.length - NONCE);
        } catch (AEADBadTagException | KeyPermanentlyInvalidatedException e) {
            return null;
        }
    }
}
