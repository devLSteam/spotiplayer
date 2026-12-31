// Finds out which account at Spotify belongs to a user, so that nobody can
// pose as somebody else in notes. The app only passes on the code of a sign-in
// without any permissions. The token for it is asked for here, used once to
// learn the name, and never stored or logged.

const SERVER = Deno.env.get("SUPABASE_URL")!;
const SECRET = Deno.env.get("SUPABASE_SERVICE_ROLE_KEY")!;
// As in core/src/auth.rs. Not a secret.
const CLIENT_ID = "65b708073fc0480ea92a077233ca87bd";
const REDIRECT = "http://127.0.0.1:8898/login";
// As in core/src/web.rs: what the web player asks. A new one may bring a new hash.
const PROFILE = "08ffb4730af3746e04a8301396f20875dbbce10c75243803091a9274eacc8ac0";
const BROWSER =
  "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";

function answer(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

const refuse = (status: number, message: string) => answer(status, { message });

// The name of whoever the token belongs to, only ever as Spotify says it. The
// public address for that is last, as it refuses most with "too many requests":
// it counts those of all apps with this id together.
async function nameOf(token: Record<string, unknown>): Promise<unknown> {
  if (typeof token.username === "string" && token.username) {
    console.info("name from the token");
    return token.username;
  }
  const Authorization = `Bearer ${token.access_token}`;
  const asked = await fetch("https://api-partner.spotify.com/pathfinder/v2/query", {
    method: "POST",
    headers: {
      Authorization,
      "Content-Type": "application/json;charset=UTF-8",
      "App-Platform": "WebPlayer",
      "User-Agent": BROWSER,
    },
    body: JSON.stringify({
      operationName: "profileAttributes",
      variables: {},
      extensions: { persistedQuery: { version: 1, sha256Hash: PROFILE } },
    }),
  });
  const name = (await asked.json().catch(() => null))?.data?.me?.profile?.username;
  if (typeof name === "string" && name) {
    console.info("name from the web player");
    return name;
  }
  console.warn("web player refused", asked.status);
  const profile = await fetch("https://api.spotify.com/v1/me", {
    headers: { Authorization },
  });
  if (!profile.ok) {
    console.warn("profile refused", profile.status);
    return null;
  }
  console.info("name from the profile");
  return (await profile.json()).id;
}

Deno.serve(async (request) => {
  if (request.method !== "POST") return refuse(405, "POST only");
  try {
    // The gateway does not check who asks, so this does.
    const asked = await fetch(`${SERVER}/auth/v1/user`, {
      headers: {
        apikey: SECRET,
        Authorization: request.headers.get("Authorization") ?? "",
      },
    });
    if (!asked.ok) return refuse(401, "not signed in");
    const user = await asked.json();

    const { code, verifier } = await request.json().catch(() => ({}));
    const fine = (text: unknown) =>
      typeof text === "string" && text.length > 0 && text.length < 2000;
    if (!fine(code) || !fine(verifier)) return refuse(400, "unreadable");

    const exchanged = await fetch("https://accounts.spotify.com/api/token", {
      method: "POST",
      body: new URLSearchParams({
        client_id: CLIENT_ID,
        grant_type: "authorization_code",
        code,
        redirect_uri: REDIRECT,
        code_verifier: verifier,
      }),
    });
    if (!exchanged.ok) {
      console.warn("token refused", exchanged.status);
      return refuse(502, "Spotify refused the sign-in");
    }
    const id = await nameOf(await exchanged.json());
    if (!fine(id)) {
      return refuse(502, "Spotify did not say who you are. Try again later");
    }

    const linked = await fetch(`${SERVER}/rest/v1/rpc/link_spotify`, {
      method: "POST",
      headers: {
        apikey: SECRET,
        Authorization: `Bearer ${SECRET}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({ account: user.id, spotify: id }),
    });
    if (!linked.ok) {
      console.error("not stored", linked.status);
      return refuse(500, "This could not be stored");
    }
    return answer(200, { spotify: id });
  } catch (e) {
    console.error("failed", e instanceof Error ? e.name : "");
    return refuse(500, "Something went wrong");
  }
});
