// Finds out which account at Spotify belongs to a user, so that nobody can
// pose as somebody else in notes. The app only passes on the code of a sign-in
// without any permissions. The token for it is asked for here, used once to
// learn the name, and never stored or logged.

const SERVER = Deno.env.get("SUPABASE_URL")!;
const SECRET = Deno.env.get("SUPABASE_SERVICE_ROLE_KEY")!;
// As in core/src/auth.rs. Not a secret.
const CLIENT_ID = "65b708073fc0480ea92a077233ca87bd";
const REDIRECT = "http://127.0.0.1:8898/login";

function answer(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

const refuse = (status: number, message: string) => answer(status, { message });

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
    const { access_token } = await exchanged.json();

    const profile = await fetch("https://api.spotify.com/v1/me", {
      headers: { Authorization: `Bearer ${access_token}` },
    });
    if (!profile.ok) {
      console.warn("profile refused", profile.status);
      return refuse(502, "Spotify did not say who you are. Try again later");
    }
    const { id } = await profile.json();
    if (!fine(id)) return refuse(502, "Spotify did not say who you are");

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
