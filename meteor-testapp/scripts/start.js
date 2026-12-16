// Sandstorm launcher for the Mongo-free Meteor account and AppHooks test fixture.
process.env.PORT ||= "4000";
process.env.ROOT_URL ||= `http://127.0.0.1:${process.env.PORT}`;
// The browser reaches the grain through the shell's HTTP or HTTPS gateway.
// Use its origin for SockJS even though the internal server uses HTTP.
process.env.DDP_DEFAULT_CONNECTION_URL = "/";
require("/main.js");
