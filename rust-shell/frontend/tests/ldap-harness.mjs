// A loopback directory for the installed login test. Implements simple bind,
// subtree search and unbind using LDAP's definite-length BER framing.
import {createServer} from 'node:tls';
import assert from 'node:assert/strict';

function element(tag, ...parts) {
  const value = Buffer.concat(parts.map(part => Buffer.from(part)));
  assert.ok(value.length < 65536);
  const length = value.length < 128 ? [value.length] : [0x82,value.length >> 8,value.length & 255];
  return Buffer.concat([Buffer.from([tag,...length]),value]);
}
function read(buffer) {
  if (buffer.length < 2) return;
  let size=buffer[1], offset=2;
  if (size >= 128) {
    const bytes=size-128;
    assert.ok(bytes>0 && bytes<=4);
    if(buffer.length<offset+bytes) return;
    size=buffer.readUIntBE(offset,bytes);offset+=bytes;
  }
  if(buffer.length<offset+size) return;
  return {tag:buffer[0],value:buffer.subarray(offset,offset+size),rest:buffer.subarray(offset+size)};
}
export async function ldapFixture(tls) {
  const dn='uid=alice,dc=test', binds=[], searches=[], errors=[];
  const result=(tag,status)=>element(tag,element(10,[status]),element(4,''),element(4,''));
  const directory={cn:'Directory Alice',uid:'alice',mail:'alice@directory.test',storage:'12345',isAdmin:'true',signupKey:'directory',userPassword:'must-be-omitted'};
  const server=createServer(tls,socket=>{
    let buffered=Buffer.alloc(0), bound=false;
    socket.on('error',()=>{});
    socket.on('data',chunk=>{
      buffered=Buffer.concat([buffered,chunk]);
      try {
        for(let message;(message=read(buffered));) {
          buffered=message.rest;
          const id=read(message.value), op=read(id.rest);
          const send=value=>socket.write(element(48,element(2,id.value),value));
          if(op.tag===0x42) {socket.end();return;}
          if(op.tag===0x60) {
            const name=read(read(op.value).rest), password=read(name.rest).value.toString();
            const user=name.value.toString();
            binds.push(user);
            bound=user==='cn=reader' && password==='reader-password';
            send(result(0x61,bound || (user===dn && password==='directory-password') ? 0 : 49));
          } else {
            assert.equal(op.tag,0x63);
            const base=read(op.value);assert.equal(base.value.toString(),'dc=test');
            const fields=op.value.toString('latin1');searches.push(fields);
            if(fields.includes('alice')) {
              const attrs=Object.entries(directory).map(([key,value])=>element(48,element(4,key),element(49,element(4,value))));
              send(element(0x64,element(4,dn),element(48,...attrs)));
            }
            send(result(0x65,0));
          }
        }
      } catch(error) {errors.push(String(error));socket.destroy();}
    });
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  return {port:server.address().port, binds, searches, errors, directory,
    close:()=>new Promise(resolve=>server.close(resolve))};
}
