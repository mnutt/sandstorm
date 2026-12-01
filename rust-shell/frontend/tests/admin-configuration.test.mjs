import assert from 'node:assert/strict';
import { test } from 'node:test';
import { build } from 'vite';
import { fileURLToPath } from 'node:url';

const output = await build({configFile:false,logLevel:'silent',build:{
  write:false,lib:{entry:fileURLToPath(new URL('../src/lib/shell-configuration.ts',import.meta.url)),formats:['es']},
}});
const code=output[0].output.find(item=>item.type==='chunk').code;
const {maintenanceBanner}=await import('data:text/javascript;base64,'+Buffer.from(code).toString('base64'));
const time='2026-12-01T14:00:00.000Z';
const now=Date.parse(time);
const defaults={adminAlert:'',adminAlertTime:'',adminAlertUrl:'',accountExpires:''};

test('banner renders repeated placeholders literally, with encoded app names in links',()=>{
  const schedule=new Date(time);
  const settings={...defaults,adminAlert:'$APPNAME at $TIME $DATE $APPNAME',adminAlertTime:time,
    adminAlertUrl:'https://example.test/report?app=$APPNAME'};
  assert.deepEqual(maintenanceBanner(settings,'A/$&',now),{
    text:'A/$& at '+schedule.toLocaleTimeString()+' '+schedule.toLocaleDateString()+' A/$&',
    link:'https://example.test/report?app=A%2F%24%26',
  });
});

test('countdowns honor date, expiration and stale boundaries',()=>{
  const settings={...defaults,adminAlert:'Restart $IN_COUNTDOWN',adminAlertTime:time};
  for(const [offset,value] of [[-3601000,'in 1 hour'],[-120000,'in 2 minutes'],[-500,'any moment'],[3600000,'any moment']]) {
    assert.equal(maintenanceBanner(settings,'',now+offset).text,'Restart '+value);
  }
  assert.equal(maintenanceBanner(settings,'',now+3600001),undefined);
  assert.equal(maintenanceBanner({...defaults,adminAlert:'Maintenance $DATE'},'',now),undefined);
  assert.equal(maintenanceBanner({...defaults,adminAlert:'Expires $ACCOUNT_EXPIRES_IN'},'',now),undefined);
  assert.equal(maintenanceBanner({...defaults,adminAlert:'Expires $ACCOUNT_EXPIRES_IN',accountExpires:time},'',now-10000).text,'Expires in 10 seconds');
});
