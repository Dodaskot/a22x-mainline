"""In-memory supplementary-service fixtures. No controller or system bus is required."""
import unittest

import a22x_ims as A
import ims as I
import ussi as policy

DIAL = '*321#'
MENU = 'Послуги\n1 — баланс\n2 — умови'
RESULT = 'Відповідь < & >'
TEST_NET = '00101'
TEST_DOM = 'ims.example.invalid'
INVITE_ANSWER = ('v=0\r\no=- 1 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\n'
                 't=0 0\r\nm=audio 0 RTP/AVP 96\r\na=rtpmap:96 AMR/8000/1\r\n')


def reply(request, code=200, tag='server', body=None, accept=True, contact=True, routes=()):
    msg = 'SIP/2.0 %d Fixture\r\n' % code
    for name in ('Via', 'From', 'To', 'Call-ID', 'CSeq'):
        value = I.header(request, name)
        if name == 'To' and tag and ';tag=' not in value:
            value += ';tag=' + tag
        msg += '%s: %s\r\n' % (name, value)
    if body is None:
        body = INVITE_ANSWER if request.startswith('INVITE ') and code == 200 else ''
    if body:
        if accept:
            msg += 'Recv-Info: g.3gpp.ussd\r\n'
        if contact:
            msg += 'Contact: <sip:ussd@server.example.invalid>\r\n'
        for route in routes:
            msg += 'Record-Route: %s\r\n' % route
        msg += 'Content-Type: application/sdp\r\n'
    return msg + 'Content-Length: %d\r\n\r\n%s' % (len(body.encode()), body)


def signal(request, method, seq=1, body='', tag='server', content=A.USSI_CONTENT,
           package=A.USSI_INFO, disposition='Info-Package', protocol='UDP', branch='unit'):
    msg = ('%s sip:ue@example.invalid SIP/2.0\r\n'
           'Via: SIP/2.0/%s [2001:db8::8]:6000;branch=z9hG4bK-%s-%d\r\n'
           'To: %s\r\nFrom: %s;tag=%s\r\nCall-ID: %s\r\nCSeq: %d %s\r\n'
           % (method, protocol, branch, seq, I.header(request, 'From'), I.header(request, 'To'),
              tag, I.header(request, 'Call-ID'), seq, method))
    if method == 'INFO':
        msg += 'Info-Package: %s\r\n' % package
        if disposition:
            msg += 'Content-Disposition: %s\r\n' % disposition
    if body:
        msg += 'Content-Type: %s\r\n' % content
    return msg + 'Content-Length: %d\r\n\r\n%s' % (len(body.encode()), body)


class Policy(unittest.TestCase):
    def setUp(self):
        self.voice = {TEST_NET:{}}
        self.row = dict.fromkeys(policy.QUALIFIERS, '')
        self.row.update(mccmnc=TEST_NET,mnoname='Example@locale')
        self.profile = {'mnoname':'Example','pdn':'ims','support_3gpp_ussi':True}
        self.pref = {'mnoname':'Example','ussd_domain_setting':'PSCS'}

    def select(self, rows=None, profiles=None, prefs=None):
        rows = [self.row] if rows is None else rows
        profiles = [self.profile] if profiles is None else profiles
        prefs = [self.pref] if prefs is None else prefs
        default = {'support_3gpp_ussi':False,'send_bye_for_ussi':False}
        settings = {'defaultsetting':{'ussd_domain_setting':'CS','ussi_exempt':1},'globalsetting':prefs}
        return policy.eligible(self.voice,rows,[default]+profiles,settings,'exampleruntime')[0]

    def test_domain_and_flags(self):
        self.assertEqual(self.select(),{TEST_NET:'exempt'})
        for value in ('PS','PSCS'):
            self.assertEqual(self.select(prefs=[dict(self.pref,ussd_domain_setting=value,ussi_exempt=0)]),
                             {TEST_NET:'online'})
        for value in ('CS','CS_ALWAYS',None,'unknown'):
            self.assertEqual(self.select(prefs=[dict(self.pref,ussd_domain_setting=value)]),{})
        for profile in (dict(self.profile,support_3gpp_ussi=False),dict(self.profile,send_bye_for_ussi=True)):
            self.assertEqual(self.select(profiles=[profile]),{})

    def test_do_not_guess(self):
        self.assertEqual(self.select(rows=[]),{})
        self.assertEqual(self.select(prefs=[]),{})
        self.assertEqual(self.select(profiles=[self.profile,self.profile]),{})
        self.assertEqual(self.select(prefs=[self.pref,self.pref]),{})
        for key in policy.QUALIFIERS:
            self.assertEqual(self.select(rows=[dict(self.row,**{key:'test'})]),{})
        for tag in ('Other','Example@different'):
            self.assertEqual(self.select(rows=[self.row,dict(self.row,mnoname=tag)]),{})

    def test_settings_comments(self):
        data = policy.parse_settings('{"domain":"x//y",//line\n"test":"/*inside*/"/*more*/}')
        self.assertEqual(data,dict(domain='x//y',test='/*inside*/'))

    def test_operator_with_additional_runtime_requirements(self):
        self.assertEqual(self.select(rows=[dict(self.row,mnoname='ExampleRuntime@variant')],
                                     profiles=[dict(self.profile,mnoname='ExampleRuntime')],
                                     prefs=[dict(self.pref,mnoname='ExampleRuntime')]), {})


class Document(unittest.TestCase):
    def test_result(self):
        self.assertEqual(A.ussi_read(A.ussi_xml(RESULT)),(RESULT, None))
        self.assertEqual(A.ussi_read(A.ussi_xml(MENU)),(MENU, None))
        self.assertEqual(A.ussi_read('<ussd-data><language>uk</language><ussd-string>А</ussd-string>'
                                     '<anyExt><name>x</name></anyExt></ussd-data>'), ('А', None))

    def test_codes(self):
        for number in (1,2,3,4,0,9):
            self.assertEqual(A.ussi_read('<ussd-data><error-code>%d</error-code></ussd-data>' % number),
                             ('', number if 1 <= number <= 4 else 1))

    def test_input_validation(self):
        for value in ('', 'a'*183, '\x00', '\uffff', None):
            with self.assertRaises(ValueError):
                A.ussi_xml(value)
        with self.assertRaises(ValueError):
            A.ussi_xml('foo',2)
        self.assertEqual(A.ussi_xml('a<&').count('a&lt;&amp;'),1)

    def test_message_validation(self):
        for value in ('', '<broken>', '<invalid/>', '<ussd-data/>',
                      '<ussd-data><ussd-string>a</ussd-string><ussd-string>b</ussd-string></ussd-data>',
                      '<ussd-data><language>de-DE</language><ussd-string>A</ussd-string></ussd-data>',
                      '<ussd-data><ussd-string><nested/></ussd-string></ussd-data>',
                      '<ussd-data><error-code>bad</error-code></ussd-data>',
                      '<ussd-data><ussd-string>' + 'a'*2049 + '</ussd-string></ussd-data>'):
            with self.assertRaises(ValueError):
                A.ussi_read(value)
