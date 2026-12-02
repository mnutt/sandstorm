export async function chargeMailAllowance(users, accountId, session, deadline = Infinity) {
  const limit = 50;
  // Use Mongo's clock for both admission and rollover. Concurrent senders compete
  // for the last slot on the same account document, including across midnight.
  const today = { $dateTrunc: { date: "$$NOW", unit: "day" } };
  const previousDay = { $lt: [{ $ifNull: ["$dailySentMailDay", today] }, today] };
  const count = { $ifNull: ["$dailySentMailCount", 0] };
  const used = { $cond: [previousDay, 0, count] };
  const updated = await users.updateOne({
    _id: accountId, suspended: { $exists: false },
    $expr: Number.isFinite(deadline) ? { $and: [
      { $lt: [used, limit] }, { $lt: [{ $toLong: "$$NOW" }, deadline] },
    ] } : { $lt: [used, limit] },
  }, [{ $set: {
    dailySentMailDay: { $max: ["$dailySentMailDay", today] },
    dailySentMailCount: { $add: [used, 1] },
  } }], { session });

  if (updated.matchedCount === 0) {
    if (deadline <= Date.now() || !await users.findOne(
        { _id: accountId, suspended: { $exists: false } }, { session, projection: { _id: 1 } })) {
      throw new Error("Couldn't update daily sent mail count.");
    }

    throw new Error(
        "Sorry, you've reached your e-mail sending limit for today. Currently, Sandstorm " +
        "limits each user to " + limit + " e-mails per day for spam control reasons. " +
        "Please feel free to contact us if this is a problem.");
  }
}
