"use strict";

module.exports["Backend restores clean up failures and serialize deletion"] = function (browser) {
  browser.loginDevAccount().uploadTestApp().frame(null).timeouts("script", 60000)
    .executeAsync(function (done) {
      Meteor.callAsync("testBackupRestoreLifecycle", location.pathname.split("/")[2])
        .then(ok => done({ok}), error => done({error: error.message}));
    }, [], result => {
      browser.assert.equal(result.value.error, undefined, "backend restore lifecycle succeeds");
      browser.assert.equal(result.value.ok, true);
    }).end();
};
