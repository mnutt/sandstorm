import {connect, createServer} from 'node:net';
import {createRequire} from 'node:module';
import {TLSSocket,createSecureContext} from 'node:tls';
import {once} from 'node:events';
import {execFileSync} from 'node:child_process';
import {mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';

export function incomingMailFixture(certChain) {
  const nodemailer = createRequire(new URL('../../../shell/package.json',import.meta.url))('nodemailer');
  // Nodemailer ends its side of STARTTLS but the sockets can keep Node
  // alive until the peer's idle timeout. Own them through test teardown.
  const sockets = [];
  const incoming = nodemailer.createTransport({host:'127.0.0.1',port:Number(process.env.SMTP_LISTEN_PORT),
    getSocket({host, port}, callback) {
      const socket = connect(port, host, () => {
        socket.off('error', callback);
        callback(null, {connection: socket});
      });
      socket.once('error', callback);
      sockets.push(socket);
    },
    requireTLS:true,tls:{ca:certChain,servername:'local.sandstorm.io'}});
  return {
    sendMail: message => incoming.sendMail(message),
    close() {
      incoming.close();
      for (const socket of sockets) socket.destroy();
    },
  };
}

export async function signedSmtpFixture(caPath, caKeyPath) {
  const directory = await mkdtemp(join(tmpdir(), 'sandstorm-smtp-fixture-'));
  try {
    const key = join(directory, 'key.pem'), csr = join(directory, 'relay.csr');
    const cert = join(directory, 'cert.pem'), extensions = join(directory, 'extensions');
    await writeFile(extensions, 'basicConstraints=CA:FALSE\nsubjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n');
    execFileSync('openssl', ['req','-new','-newkey','rsa:2048','-nodes','-subj','/CN=SMTP fixture',
      '-keyout',key,'-out',csr], {stdio:'ignore'});
    execFileSync('openssl', ['x509','-req','-in',csr,'-CA',caPath,'-CAkey',caKeyPath,
      '-set_serial','4','-days','1','-extfile',extensions,'-out',cert], {stdio:'ignore'});
    const smtp = await smtpFixture({key:await readFile(key), cert:await readFile(cert)});
    smtp.caPem = await readFile(caPath, 'utf8');
    return smtp;
  } finally {
    await rm(directory, {recursive:true, force:true});
  }
}

// Disposable local SMTP sink. Never forwards messages to an external recipient.
export async function smtpFixture(tls) {
  const state={messages:[],errors:[],startTls:false,reject:false,authentications:0,connections:0,rejectedRecipients:0};
  const sockets=new Set();
  const secureContext=createSecureContext(tls);
  function connection(socket,secure=false) {
    if (!secure) state.connections++;
    sockets.add(socket);socket.on('close',()=>sockets.delete(socket));socket.on('error',()=>{});
    let buffer='',data=null,authenticated=false,authChallenge=false;
    let sender, recipients=[];
    const authenticate=value=>{
      if(!secure || Buffer.from(value,'base64').toString()!=='\0fixture\0password') {
        state.errors.push('Unexpected SMTP authentication');socket.write('535 Authentication failed\r\n');
      } else {authenticated=true;state.authentications++;socket.write('235 Authenticated\r\n');}
    };
    function receive(chunk) {
      buffer+=chunk.toString();
      while(buffer.includes('\r\n')) {
        const end=buffer.indexOf('\r\n'),line=buffer.slice(0,end);buffer=buffer.slice(end+2);
        if(data!==null) {
          if(line==='.') {
            state.messages.push({raw:data.join('\r\n'),accepted:!state.reject,sender,recipients});
            data=null;
            if (state.disconnectAfterData) { socket.destroy(); return; }
            socket.write(state.reject?'550 Test rejection\r\n':'250 Queued\r\n');
          }
          else data.push(line.startsWith('..')?line.slice(1):line);
        } else if(authChallenge) {authChallenge=false;authenticate(line);}
        else if(/^EHLO |^HELO /.test(line)) socket.write('250-localhost\r\n250-8BITMIME\r\n'+(state.startTls&&!secure?'250 STARTTLS\r\n':secure?'250 AUTH PLAIN\r\n':'250 OK\r\n'));
        else if(line==='STARTTLS') {
          socket.write('220 Start TLS\r\n');socket.off('data',receive);
          connection(new TLSSocket(socket,{isServer:true,secureContext}),true);return;
        } else if(line.startsWith('AUTH PLAIN')) {
          const value=line.slice(10).trim();if(value)authenticate(value);else{authChallenge=true;socket.write('334 \r\n');}
        } else if(line==='RCPT TO:<unavailable@example.test>') {
          state.rejectedRecipients++;
          socket.write('550 Unknown recipient\r\n');
        } else if(line.startsWith('MAIL FROM:')||line.startsWith('RCPT TO:')) {
          if (state.startTls && !authenticated) { socket.write('530 Authentication required\r\n'); continue; }
          const address = line.match(/<([^>]*)>/)?.[1];
          if (line.startsWith('MAIL FROM:')) { sender=address; recipients=[]; }
          else recipients.push(address);
          socket.write('250 OK\r\n');
        } else if(line==='DATA') {data=[];socket.write('354 End with dot\r\n');}
        else if(line==='QUIT') socket.end('221 Bye\r\n');
        else if(line==='RSET'||line==='NOOP') socket.write('250 OK\r\n');
        else {state.errors.push('Unexpected SMTP command');socket.write('500 Unknown command\r\n');}
      }
    }
    socket.on('data',receive);if(!secure)socket.write('220 localhost test SMTP\r\n');
  }
  const server=createServer(socket=>connection(socket));server.listen(0,'127.0.0.1');await once(server,'listening');
  return {...state,get connections(){return state.connections},get rejectedRecipients(){return state.rejectedRecipients},get messages(){return state.messages},get errors(){return state.errors},get authentications(){return state.authentications},
    set disconnectAfterData(value){state.disconnectAfterData=value},set startTls(value){state.startTls=value},set reject(value){state.reject=value},port:server.address().port,
    async close(){for(const socket of sockets)socket.destroy();await new Promise(resolve=>server.close(resolve));}};
}
export function textBody(message) {
  const [headers,...rest]=message.split('\r\n\r\n');const body=rest.join('\r\n\r\n');
  if(/Content-Transfer-Encoding: base64/i.test(headers))return Buffer.from(body,'base64').toString();
  if(/Content-Transfer-Encoding: quoted-printable/i.test(headers))return body.replace(/=\r\n/g,'').replace(/=([\dA-F]{2})/gi,(_,hex)=>String.fromCharCode(parseInt(hex,16)));
  return body;
}
