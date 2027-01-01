#!/usr/bin/env python3
"""Draws the pictures of the README: python3 make_images.py [FOLDER]
Writes one SVG for light and one for dark, in English and Chinese, and the
share picture. Needs nothing but Python. Change the name, the colours or the
words here, and run it again."""
import os, sys

NAME, CMD = 'SmartQueue', 'smartqueue'
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.abspath(__file__))

THEMES = {
    'light': dict(ink='#1a1e24', dim='#59636e', line='#c4ccd5', box='#f4f6f8', apps='#dde2e8', hatch='#b9c2cc', red='#cf222e', redbg='#ffebe9', bg='#ffffff'),
    'dark': dict(ink='#eef2f6', dim='#9aa4af', line='#3f4752', box='#161b22', apps='#2c333c', hatch='#59636e', red='#ff7b72', redbg='#3a1a1c', bg='#0d1117'),
}
# One colour for each job, the same in every picture. Red is only for trouble.
JOB = dict(blue='#3d84f5', amber='#e49c00', pink='#e06fb0', green='#17a77a')
SANS = {
    'en': "-apple-system,BlinkMacSystemFont,'Segoe UI','Helvetica Neue',Arial,sans-serif",
    'zh': "-apple-system,BlinkMacSystemFont,'PingFang SC','Microsoft YaHei','Noto Sans CJK SC',sans-serif",
}
MONO = "ui-monospace,SFMono-Regular,Menlo,Consolas,'DejaVu Sans Mono',monospace"

W = {
    'en': dict(
        build='App build', tests='Test suite', model='Local model', export='Data export', apps='macOS and apps',
        waiting='Waiting in line', running='Running', load='load right now', done='Done',
        hero_alt=f'Without a queue, four heavy jobs start at once. Together with macOS and apps they want 41 GB on a Mac that has 32. With {NAME} two run, two wait in line, and each starts by itself when its memory is free. The live CPU and GPU load is shown as well.',
        all='Everything at once', with_='With ' + NAME, over=('9 GB', 'too much'), mem=('32 GB of', 'memory'),
        slow=('The Mac runs out of memory', 'and gets slow.'), kept='4.8 GB kept free',
        auto=('starts by itself', 'as soon as it fits'), next=lambda need, free: f'next: needs {need} GB, {need - free:.1f} GB are missing',
        flow_alt='A job is submitted. If it fits, it runs until it is done. If not, it waits in line and starts when memory is free. If memory runs out anyway, the least important job that may be stopped is stopped and goes back in line.',
        submit='Submit', submit_=('with the memory it needs', 'at its peak'), running_=('several at a time, as long', 'as they fit'),
        done_=('exit code for 30 days,', 'output for one day'), waiting_=('and it tells you how much', 'memory is missing'),
        stopped='Stopped', stopped_=('least important job first, only if', 'you said that it may be stopped'),
        fits='it fits', fits_not='it does not fit yet', free='memory is free', last=('last resort: memory', 'runs out anyway'), again='runs again',
        struct_alt='You, your scripts and AI agents submit jobs to one scheduler. It measures the free memory, decides who runs and who waits, writes each step to disk first, and gives each job its own supervisor.',
        who='Who submits jobs', you='You', scripts='Scripts', agents='AI agents, over MCP', decides='What decides', runs='Jobs, each with a supervisor',
        sched='Scheduler', sched_=('always on, about 5 MB when idle', 'measures the free memory', 'decides who runs and who waits', 'writes each step to disk first'),
        home=('settings,', 'job records and output'),
        look_alt='What it looks at. Memory and GPU shares decide what starts. The CPU and GPU load of the whole Mac is shown live and kept in the record of each job.',
        look=('Memory', 'GPU', 'CPU and GPU load'), decides_='decides what starts', shown='shown live and recorded',
        look1=('A job starts when its memory is', 'really free, other apps included.'),
        look2=('100 shares in total. A GPU job', 'takes 50 unless you say otherwise.'),
        look3=('For the whole Mac, right now and', 'while each of your jobs ran.'), free_mem='free', kept_='kept',
        mcp_alt='An AI agent submits a job over MCP and says that it needs 12 GB. The answer comes at once: job 7 is waiting, 7.8 GB are missing. It starts by itself as soon as it fits. The agent waits for job 7 and learns that it has succeeded, with the last lines of its output.',
        agent='Your AI agent', over_mcp='over MCP', calls=(('submit', './train.sh, needs 12 GB'), 'job 7 is waiting: 7.8 GB are missing', ('wait', 'for job 7'), 'job 7 succeeded, with the last lines of its output'),
        free_=('free for', 'other work'), says=('waiting in line', 'running as soon', 'as it fits', 'done'),
        order_alt='The same five waiting jobs under three strategies. By level, then projects take turns: report, website 1, app, website 2, website 3. By level, then first come, first served: report, website 1, website 2, website 3, app. Projects take turns: website 1, app, report, website 2, website 3.',
        o_jobs=('website 1', 'website 2', 'website 3', 'app', 'report'), high='high', o_line=('The line', 'in order of arrival, one color per project'), o_start='starts first',
        o_rules=('Important first, then projects take turns', 'Important first, then first come, first served', 'Projects take turns'), default='(default)',
        set_alt='The main settings and where they act. On the line: big_job_wait and folder_level. On the memory: reserve and gpu_slots. On finished jobs: log_keep and keep_days.',
        s_export='Export', s_model='Model', s_tests='Tests', s_train='Training', output='output', record='record',
        big_job_wait=('after this long, room is', 'kept free for a big job'), folder_level=('move the jobs of a project', 'one level up or down'),
        reserve=('a job only starts if this much', 'memory stays free'), gpu_slots=('the most GPU jobs at a time,', 'auto means up to 4'),
        log_keep=('how long the output', 'of a job is kept'), keep_days=('how long the record', 'of a job is kept'),
    ),
    'zh': dict(
        build='编译 App', tests='跑测试', model='本地模型', export='导出数据', apps='系统和其他应用',
        waiting='排队中', running='正在跑', load='实时负载', done='跑完了',
        hero_alt=f'不排队：四个吃内存的任务同时开跑，加上系统和其他应用要 41 GB，而这台 Mac 只有 32 GB。用 {NAME}：两个在跑，两个排队，内存一够就自动开始。同时显示 CPU 和 GPU 的实时负载。',
        all='一起全开', with_='用 ' + NAME, over=('超出', '9 GB'), mem=('内存', '32 GB'),
        slow=('内存不够用，', 'Mac 变得很慢。'), kept='留出 4.8 GB',
        auto=('装得下了，', '就自动开始'), next=lambda need, free: f'下一个要 {need} GB，还差 {need - free:.1f} GB',
        flow_alt='提交任务。装得下就马上跑，直到跑完；装不下就排队，等内存空出来再开始。如果内存还是用光了，就从你允许停的任务里停掉最不重要的一个，让它重新排队。',
        submit='提交', submit_=('写明最多要用', '多少内存'), running_=('只要装得下，', '就几个一起跑'),
        done_=('退出码留 30 天，', '输出留 1 天'), waiting_=('会告诉你', '还差多少内存'),
        stopped='被停掉', stopped_=('先停最不重要的，', '而且只停你允许停的'),
        fits='装得下', fits_not='暂时装不下', free='内存空出来了', last=('最后的手段：', '内存还是用光了'), again='之后重跑',
        struct_alt='你、脚本和 AI agent 把任务交给同一个调度程序。它查看还空着多少内存，决定谁跑、谁等，每一步先写进硬盘，并给每个任务配一个监控进程。',
        who='谁来提交', you='你', scripts='脚本', agents='AI agent，通过 MCP', decides='谁来安排', runs='跑的任务，各有一个监控进程',
        sched='调度程序', sched_=('一直开着，空闲时约占 5 MB 内存', '查看还空着多少内存', '决定谁跑、谁等', '每一步都先写进硬盘'),
        home=('存放设置、', '任务记录和输出'),
        look_alt='它看哪些数据。内存和 GPU 份额决定谁能开始。整台 Mac 的 CPU 和 GPU 负载会实时显示，并写进每个任务的记录。',
        look=('内存', 'GPU', 'CPU 和 GPU 负载'), decides_='决定谁能开始', shown='实时显示，并且记录下来',
        look1=('任务要的内存真的空着，才会开始。', '其他应用占着的，不算空闲。'),
        look2=('一共 100 份。每个 GPU 任务占 50，', '也可以自己写明占多少。'),
        look3=('整台 Mac 现在有多忙，', '每个任务跑的时候有多忙。'), free_mem='空闲', kept_='留出',
        mcp_alt='AI agent 通过 MCP 提交一个任务，写明要 12 GB 内存。马上得到回答：任务 7 在排队，还差 7.8 GB。装得下了它就自动开始。agent 等任务 7 跑完，得知它成功了，并拿到输出的最后几行。',
        agent='你的 AI agent', over_mcp='通过 MCP', calls=(('submit', './train.sh，要 12 GB'), '任务 7 在排队：还差 7.8 GB', ('wait', '等任务 7'), '任务 7 成功了，附上输出的最后几行'),
        free_=('这时可以', '先做别的'), says=('排队中', '装得下了，', '就自动开始跑', '跑完了'),
        order_alt='同样五个在排队的任务，换三种策略。先看优先级，再让各个项目轮流：报告、网站 1、App、网站 2、网站 3。先看优先级，再先来先跑：报告、网站 1、网站 2、网站 3、App。各个项目轮流：网站 1、App、报告、网站 2、网站 3。',
        o_jobs=('网站 1', '网站 2', '网站 3', 'App', '报告'), high='优先级高', o_line=('排队中', '按提交的先后，同色的是同一个项目'), o_start='最先开始',
        o_rules=('重要的先跑，同级的项目轮流', '重要的先跑，同级的先来先跑', '各个项目轮流'), default='（默认）',
        set_alt='主要的设置，以及它们管哪一段。排队：big_job_wait 和 folder_level。内存：reserve 和 gpu_slots。跑完的任务：log_keep 和 keep_days。',
        s_export='导出', s_model='模型', s_tests='测试', s_train='训练', output='输出', record='记录',
        big_job_wait=('大任务等了这么久，', '就开始给它留位置'), folder_level=('某个项目的任务，', '优先级调高或调低一级'),
        reserve=('要能留出这么多空闲内存，', '新任务才会开始'), gpu_slots=('最多几个 GPU 任务一起跑，', 'auto 表示最多 4 个'),
        log_keep=('任务的输出保留多久',), keep_days=('任务的记录保留多少天',),
    ),
}


def style(theme, lang, extra=''):
    v = ';'.join(f'--{k}:{c}' for k, c in THEMES[theme].items())
    j = ';'.join(f'--{k}:{c}' for k, c in JOB.items())
    return f'''<style>
    /* The light and the dark file differ only in the next line. */
    svg{{{v}}}
    svg{{{j}}}
    text{{font-family:{SANS[lang]};font-size:16px;fill:var(--ink)}}
    .h{{font-size:21px;font-weight:700}} .b{{font-weight:600}} .t{{font-size:18px}} .d{{fill:var(--dim)}} .r{{fill:var(--red)}} .m{{font-family:{MONO};font-size:14px}}
    .on{{fill:#101317}} .s{{font-size:15px}}
    .blue{{fill:var(--blue)}} .amber{{fill:var(--amber)}} .pink{{fill:var(--pink)}} .green{{fill:var(--green)}} .apps{{fill:var(--apps)}}
    .box{{fill:var(--box);stroke:var(--line);stroke-width:1.5}}
    .wall{{fill:none;stroke:var(--ink);stroke-width:2.5;stroke-linecap:round}} .floor{{stroke:var(--line);stroke-width:2.5;stroke-linecap:round}}
    .a{{fill:none;stroke:var(--dim);stroke-width:2;marker-end:url(#a)}}
{extra}  </style>
  <defs>
    <pattern id="hatch" width="8" height="8" patternUnits="userSpaceOnUse" patternTransform="rotate(45)"><path d="M0 0V8" stroke="var(--hatch)" stroke-width="2"/></pattern>
    <marker id="a" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="12" markerHeight="12" orient="auto" markerUnits="userSpaceOnUse"><path d="M0 0L8 4L0 8z" fill="var(--dim)"/></marker>
    <marker id="ar" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="12" markerHeight="12" orient="auto" markerUnits="userSpaceOnUse"><path d="M0 0L8 4L0 8z" fill="var(--red)"/></marker>
  </defs>'''


def svg(box, alt, body):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{box}" role="img" aria-label="{alt}">\n  {body}\n</svg>\n'


def text(x, y, s, cls='', anchor=''):
    return f'<text{f" class={chr(34)}{cls}{chr(34)}" if cls else ""} x="{x:g}" y="{y:g}"{f" text-anchor={chr(34)}{anchor}{chr(34)}" if anchor else ""}>{s}</text>'


def lines(x, y, ss, cls='', anchor='', step=20):
    return ''.join(text(x, y + i * step, s, cls, anchor) for i, s in enumerate(ss))


# ---------------------------------------------------------------- hero
# The memory of a Mac with 32 GB, 1 GB is 8 units high. Four jobs take turns.
PX, BASE, BW = 8, 400, 172
TOP, FLOOR = BASE - 32 * PX, BASE - 8 * PX
S2, S1, MEM = 350, 532, 758
JOBS = [('build', 10, 'blue'), ('tests', 5, 'amber'), ('model', 12, 'pink'), ('export', 6, 'green')]


def block(name, gb, color, low=0):
    h = gb * PX
    gpu = ', GPU' if color == 'pink' else ''
    if h >= 64: words = text(14, -h + 28 + low, name, 'on b' if color != 'apps' else 'd') + text(14, -h + 48 + low, f'{gb} GB{gpu}', 'on' if color != 'apps' else 'd')
    else: words = text(14, -h / 2 + 5, name, 'on b s') + text(BW - 12, -h / 2 + 5, f'{gb} GB', 'on s', 'end')
    return f'<rect class="{color}" y="{-h + 1.5:g}" width="{BW}" height="{h - 3}" rx="6"/>{words}'


# The load of the whole Mac in each of the four states: state, CPU, GPU.
LOAD = [(1, 78, 6), (2, 41, 72), (3, 28, 74), (4, 63, 5)]


def path(i):
    """Where job i is during the 16 seconds: seconds, x, y, visible."""
    prev = JOBS[i - 1][1]
    top, clear = FLOOR - prev * PX, TOP - 10
    p = [(0, MEM, FLOOR, 1), (.4, MEM, FLOOR, 0), (.45, S2, BASE, 0), (1.3, S2, BASE, 0), (1.8, S2, BASE, 1),
         (4.8, S2, BASE, 1), (5.3, S1, BASE, 1), (8.45, S1, BASE, 1), (8.85, S1 + 70, clear, 1), (9.1, MEM, clear, 1),
         (9.5, MEM, top, 1), (12.4, MEM, top, 1), (12.75, MEM, FLOOR, 1), (16, MEM, FLOOR, 1)]
    return ' '.join(f'{s / 16 * 100:.2f}%{{transform:translate({x}px,{y}px);opacity:{o}}}' for s, x, y, o in p)


def hero(th, la):
    w = W[la]
    off = [13.7, 9.7, 5.7, 1.7]
    css = ''.join(f'    @keyframes {j[0]}{{{path(i)}}}\n' for i, j in enumerate(JOBS))
    css += '    @keyframes note{0%{opacity:0} 8%{opacity:0} 10%{opacity:1} 25%{opacity:1} 26%{opacity:0} 100%{opacity:0}}\n'
    css += '    @keyframes ok{0%{opacity:1} 3%{opacity:0} 94%{opacity:0} 96%{opacity:1} 100%{opacity:1}}\n'
    css += '    @keyframes pct{0%{opacity:0} 6%{opacity:0} 8%{opacity:1} 31%{opacity:1} 33%{opacity:0} 100%{opacity:0}}\n'
    for n, i in ('cpu', 1), ('gpu', 2):
        v = [l[i] / 100 for l in LOAD]
        css += f'    @keyframes {n}{{0%{{transform:scaleX({v[3]})}} ' + ' '.join(f'{k * 25 + 8}%{{transform:scaleX({x})}} {k * 25 + 25}%{{transform:scaleX({x})}}' for k, x in enumerate(v)) + '}\n'
        css += f'    #{n}{{animation:{n} 16s ease-in-out -1.7s infinite}}\n'
    css += '    .p{animation:pct 16s linear infinite} .p1{animation-delay:-1.7s} .p2{animation-delay:-13.7s} .p3{animation-delay:-9.7s} .p4{animation-delay:-5.7s}\n'
    css += '    .job{animation:16s ease-in-out infinite} .n{animation:note 16s linear infinite} .ok{animation:ok 16s linear infinite}\n'
    css += '    ' + ' '.join(f'#{j[0]}{{animation-name:{j[0]}}} #{j[0]},#{j[0]} .ok{{animation-delay:-{o}s}}' for j, o in zip(JOBS, off)) + '\n'
    css += '    #n1{animation-delay:-1.7s} #n2{animation-delay:-13.7s} #n3{animation-delay:-9.7s} #n4{animation-delay:-5.7s}\n'
    css += '    @media (prefers-reduced-motion:reduce){.job,.n,.ok,.p,#cpu,#gpu{animation:none}}\n'
    wall = lambda x: f'<path class="wall" d="M{x - 8} {TOP}V{BASE + 2}a6 6 0 0 0 6 6h{BW + 4}a6 6 0 0 0 6-6V{TOP}"/>'
    # left: everything at once
    L, y, left = 32, BASE, ''
    for n, gb, c in [('apps', 8, 'apps')] + JOBS:
        left += f'\n  <g transform="translate({L} {y})">{block(w[n], gb, c, 27 if gb == 12 else 0)}</g>'
        y -= gb * PX
    R = L + BW
    # right: two run, two wait
    pos = {'build': (MEM, FLOOR), 'tests': (MEM, FLOOR - 80), 'model': (S1, BASE), 'export': (S2, BASE)}
    ok = lambda gb: f'<g class="ok" opacity="0" transform="translate({BW + 24} {-gb * PX / 2:g})"><circle class="green" r="11"/><path d="M-5 0L-1.5 4L5-4" fill="none" stroke="#fff" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"/></g>'
    jobs = '\n  '.join(f'<g class="job" id="{n}" transform="translate({pos[n][0]} {pos[n][1]})">{block(w[n], gb, c)}{ok(gb)}</g>' for n, gb, c in JOBS)
    mid = (S2 + S1 + BW) / 2
    notes = ''.join(f'<text class="d n" id="n{k}" x="{mid:g}" y="455" text-anchor="middle"{"" if k == 1 else " opacity=" + chr(34) + "0" + chr(34)}>{w["next"](need, free)}</text>'
                    for k, need, free in [(1, 12, 4.2), (2, 6, 2.2), (3, 10, 1.2), (4, 5, 3.2)])
    cx = MEM + BW / 2
    bx, bw = MEM + 40, 92
    meters = ''
    for y0, n, label, c, i in ((456, 'cpu', 'CPU', 'blue', 1), (480, 'gpu', 'GPU', 'pink', 2)):
        meters += f'{text(MEM - 4, y0, label, "s")}<rect x="{bx}" y="{y0 - 11}" width="{bw}" height="11" rx="3" fill="var(--apps)"/>'
        meters += f'<g transform="translate({bx} {y0 - 11})"><rect class="{c}" id="{n}" width="{bw}" height="11" rx="3" transform="scale({LOAD[0][i] / 100} 1)"/></g>'
        meters += ''.join(f'<text class="s p p{l[0]}" x="{MEM + BW + 4}" y="{y0}" text-anchor="end"{"" if l[0] == 1 else " opacity=" + chr(34) + "0" + chr(34)}>{l[i]}%</text>' for l in LOAD)
    return svg('0 0 980 494', w['hero_alt'], f'''{style(th, la, css)}

  <!-- left: everything at once -->
  {text(24, 30, w['all'], 'h')}
  <rect x="{L - 8}" y="{y - 7}" width="{BW + 16}" height="{TOP - y + 7}" rx="8" fill="var(--redbg)"/>{left}
  {wall(L)}
  <path d="M{L - 8} {TOP}H{R + 26}" stroke="var(--red)" stroke-width="2" stroke-dasharray="6 4"/>
  <path d="M{R + 16} {y}h6V{TOP - 6}h-6" fill="none" stroke="var(--red)" stroke-width="2"/>
  {lines(R + 31, (y + TOP) / 2 - 6, w['over'], 'r b')}
  {lines(R + 31, TOP + 6, w['mem'], 'd')}
  {lines(24, 434, w['slow'], 'd', step=21)}

  <path d="M318 16V480" stroke="var(--line)" stroke-width="1.5"/>

  <!-- right: with the queue -->
  {text(S2, 30, w['with_'], 'h')}
  <rect x="{MEM}" y="{TOP}" width="{BW}" height="38" rx="4" fill="url(#hatch)" opacity=".8"/>
  <rect x="{cx - 71:g}" y="{TOP + 7}" width="142" height="24" rx="5" fill="var(--bg)"/>{text(cx, TOP + 25, w['kept'], '', 'middle')}
  <g transform="translate({MEM} {BASE})">{block(w['apps'], 8, 'apps')}</g>
  {wall(MEM)}
  <path class="floor" d="M{S2 - 8} {BASE + 8}H{S1 + BW + 8}"/>
  <path class="a" d="M{S1 + BW / 2:g} 288C{S1 + BW / 2:g} 50 {cx:g} 30 {cx:g} 128" stroke-dasharray="2 6" stroke-linecap="round"/>
  {lines(S1 + 74, 176, w['auto'], '', 'end', 21)}
  {jobs}
  {text(MEM - 4, 434, w['running'], 'b')}{text(MEM + BW + 4, 434, w['load'], 'd s', 'end')}
  {meters}
  {text(mid, 434, w['waiting'], 'b', 'middle')}
  {notes}''')


# ---------------------------------------------------------------- how it works
def flow(th, la):
    w = W[la]
    css = '    .ar{fill:none;stroke:var(--red);stroke-width:2;stroke-dasharray:5 4;marker-end:url(#ar)}\n'
    r = lambda x, y, a, b, c: f'<rect class="{c}" x="{x}" y="{y}" width="{a}" height="{b}" rx="3"/>'
    g = lambda x, y, a, b: f'<rect x="{x}" y="{y}" width="{a}" height="{b}" rx="3" fill="var(--hatch)"/>'
    pic = dict(submit=r(18, 16, 28, 17, 'blue'), waiting=r(16, 16, 10, 17, 'blue') + g(29, 16, 8, 17) + g(40, 16, 8, 17),
               running='<path class="wall" d="M17 12V36H47V12" stroke-linejoin="round"/>' + r(21, 24, 22, 8, 'blue') + g(21, 14, 22, 7),
               done='<path d="M19 25L28 34L45 15" fill="none" stroke="var(--green)" stroke-width="4.5" stroke-linecap="round" stroke-linejoin="round"/>',
               stopped='<rect x="19" y="14" width="26" height="20" rx="4" fill="none" stroke="var(--red)" stroke-width="2.5" stroke-dasharray="4 3"/>')
    box = lambda x, y, width, k: f'<g transform="translate({x} {y})"><rect class="box" width="{width}" height="94" rx="10"/>{pic[k]}{text(58, 31, w[k], "b t")}{lines(16, 61, w[k + "_"], "d")}</g>'
    return svg('0 26 960 302', w['flow_alt'], f'''{style(th, la, css)}

  {box(16, 40, 216, 'submit')}
  {box(384, 40, 232, 'running')}
  {box(724, 40, 220, 'done')}
  {box(16, 220, 264, 'waiting')}
  {box(384, 220, 276, 'stopped')}

  <path class="a" d="M234 87H380"/>{text(306, 77, w['fits'], 'd', 'middle')}
  <path class="a" d="M118 136V216"/>{text(130, 183, w['fits_not'], 'd')}
  <path class="a" d="M282 242C340 242 340 114 380 114"/>{text(346, 198, w['free'], 'd')}
  <path class="a" d="M618 87H720"/>
  <path class="ar" d="M572 136V216"/>{lines(584, 172, w['last'], 'r')}
  <path class="a" d="M382 284H284"/>{text(333, 307, w['again'], 'd', 'middle')}''')


# ---------------------------------------------------------------- what it looks at
def look(th, la):
    w = W[la]
    css = '    .g{fill:none;stroke-width:2.5;stroke-linejoin:round;stroke-linecap:round}\n'
    def panel(x, k, sub, pic, dark=True):
        return f'<g transform="translate({x} 8)"><rect class="box" width="300" height="236" rx="12"/>{text(20, 36, w["look"][k], "b t")}{text(20, 59, sub, "" if dark else "d")}{pic}{lines(20, 196, w[f"look{k + 1}"], "d")}</g>'
    def bar(x, wd, c, s, n=''):
        mid, cls = x + (wd - 3) / 2, 'd s' if c == 'apps' else 'on s'
        words = text(mid, 117, s, cls, 'middle') + text(mid, 137, n, cls, 'middle') if n else text(mid, 126, s, cls, 'middle')
        return f'<rect class="{c}" x="{x}" y="92" width="{wd - 3}" height="58" rx="5"/>{words}'
    frame = '<rect x="15" y="86" width="270" height="70" rx="8" fill="none" stroke="var(--ink)" stroke-width="2.5"/>'
    mem = frame + bar(21, 64, 'apps', 'apps' if la == 'en' else '应用') + bar(85, 97, 'pink', w['s_model']) \
        + f'{text(210, 126, w["free_mem"], "d s", "middle")}<rect x="238" y="92" width="41" height="58" rx="5" fill="url(#hatch)" opacity=".8"/><rect x="240" y="112" width="37" height="20" rx="4" fill="var(--box)"/>{text(258.5, 126, w["kept_"], "s", "middle")}'
    gpu = frame + bar(21, 130, 'pink', w['s_model'], '50') + bar(151, 79, 'green', w['s_train'], '30') + text(255, 126, '20', 'd s', 'middle')
    load = f'<path d="M62 84V116H232M62 124V156H232" fill="none" stroke="var(--line)" stroke-width="1.5"/>{text(20, 106, "CPU", "s")}{text(20, 146, "GPU", "s")}' \
        + '<path class="g" stroke="var(--blue)" d="M64 112L84 108L100 92L118 96L136 88L156 91L172 104L190 98L210 101L230 94"/><path class="g" stroke="var(--pink)" d="M64 153L84 152L100 150L116 134L136 131L156 133L176 129L194 132L210 130L230 133"/>' \
        + text(282, 106, '63%', 's', 'end') + text(282, 146, '71%', 's', 'end')
    return svg('0 0 960 252', w['look_alt'], f'''{style(th, la, css)}

  {panel(16, 0, w['decides_'], mem)}
  {panel(330, 1, w['decides_'], gpu)}
  {panel(644, 2, w['shown'], load)}''')


# ---------------------------------------------------------------- structure
def structure(th, la):
    w = W[la]
    who = lambda y, t, s: f'<g transform="translate(16 {y})"><rect class="box" width="214" height="64" rx="10"/>{text(16, 28, t, "b")}{text(16, 49, s, "d m")}</g>'
    job = lambda y, t, c: f'<g transform="translate(700 {y})"><rect class="box" width="244" height="64" rx="10"/><rect class="{c}" x="10" y="10" width="224" height="44" rx="6"/>{text(122, 38, t, "on b", "middle")}</g>'
    sc = w['sched_']
    return svg('0 4 960 276', w['struct_alt'], f'''{style(th, la)}

  {text(16, 26, w['who'], 'd')}
  {who(40, w['you'], CMD + ' submit')}
  {who(120, w['scripts'], CMD + ' … --json')}
  {who(200, w['agents'], CMD + ' mcp')}

  {text(328, 26, w['decides'], 'd')}
  <g transform="translate(328 40)">
    <rect class="box" width="280" height="224" rx="12" style="stroke:var(--ink);stroke-width:2.5"/>
    {text(20, 37, w['sched'], 'h')}
    {text(20, 61, sc[0], 'd')}
    {lines(20, 95, sc[1:], step=24)}
    <path d="M20 164H260" stroke="var(--line)" stroke-width="1.5"/>
    {text(20, 188, '~/.' + CMD, 'm d')}{text(140, 188, w['home'][0], 'd')}
    {text(20, 209, w['home'][1], 'd')}
  </g>

  {text(700, 26, w['runs'], 'd')}
  {job(40, w['build'], 'blue')}
  {job(120, w['tests'], 'amber')}
  {job(200, w['model'], 'pink')}

  <path class="a" d="M232 72C280 72 280 130 324 130"/><path class="a" d="M232 152H324"/><path class="a" d="M232 232C280 232 280 174 324 174"/>
  <path class="a" d="M610 130C655 130 655 72 696 72"/><path class="a" d="M610 152H696"/><path class="a" d="M610 174C655 174 655 232 696 232"/>''')


# ---------------------------------------------------------------- agents
def agents(th, la):
    w = W[la]
    L, R, y = 222, 726, (72, 122, 178, 228)
    call = lambda k: (f'<path class="a" d="M{L} {y[k]}H{R - 4}"/><text x="{(L + R) / 2:g}" y="{y[k] - 10}" text-anchor="middle"><tspan class="b m" style="font-size:16px">{w["calls"][k][0]}</tspan><tspan dx="10">{w["calls"][k][1]}</tspan></text>')
    answer = lambda k: f'<path class="a" d="M{R} {y[k]}H{L + 4}" stroke-dasharray="6 4"/>{text((L + R) / 2, y[k] - 10, w["calls"][k], "d", "middle")}'
    s = w['says']
    chip = lambda yy, extra='': f'<rect class="pink" x="746" y="{yy}" width="34" height="22" rx="4"/>{extra}'
    return svg('0 4 960 256', w['mcp_alt'], f'''{style(th, la)}

  <rect class="box" x="16" y="14" width="202" height="234" rx="12"/>
  {text(36, 48, w['agent'], 'b t')}{text(36, 71, w['over_mcp'], 'd')}
  {lines(36, 142, w['free_'], 'd')}
  <rect class="box" x="730" y="14" width="214" height="234" rx="12" style="stroke:var(--ink);stroke-width:2.5"/>
  {text(746, 48, NAME, 'b t')}
  {chip(112)}{text(792, 128, s[0])}
  {chip(162, '<path class="wall" d="M741 158V189H785V158" stroke-linejoin="round"/>')}{lines(798, 168, s[1:3])}
  <path d="M748 226L758 236L777 215" fill="none" stroke="var(--green)" stroke-width="4.5" stroke-linecap="round" stroke-linejoin="round"/>{text(792, 232, s[3])}
  {call(0)}
  {answer(1)}
  {call(2)}
  {answer(3)}''')


# ---------------------------------------------------------------- strategy
# Five waiting jobs from three folders; the last one has a higher level. Which starts first under each value of `order`.
ORDERS = [('["level", "turns"]', (4, 0, 3, 1, 2)), ('["level"]', (4, 0, 1, 2, 3)), ('["turns"]', (0, 3, 4, 1, 2))]


def strategy(th, la):
    w = W[la]
    X, step, wd, color = 420, 105, 97, ('blue', 'blue', 'blue', 'amber', 'green')
    def chip(k, j, y):
        up = f'<path d="M{wd - 17} 15l6-7l6 7M{wd - 11} 9v11" fill="none" stroke="#101317" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>' if j == 4 else ''
        return f'<g transform="translate({X + k * step} {y})"><rect class="{color[j]}" width="{wd}" height="44" rx="6"/>{text((wd - (14 if up else 0)) / 2, 27, w["o_jobs"][j], "on b s", "middle")}{up}</g>'
    row = lambda y, jobs: ''.join(chip(k, j, y) for k, j in enumerate(jobs))
    body = f'{text(16, 36, w["o_line"][0], "b")}{text(16, 57, w["o_line"][1], "d")}{row(20, range(5))}{text(X + 4 * step + wd / 2, 84, w["high"], "d s", "middle")}'
    body += '<path d="M16 100H944" stroke="var(--line)" stroke-width="1.5"/>'
    for i, (value, jobs) in enumerate(ORDERS):
        y = 122 + i * 74
        usual = '' if i else f'<tspan class="d" dx="10">{w["default"]}</tspan>'
        body += f'\n  <text x="16" y="{y + 16}"><tspan class="b">{w["o_rules"][i]}</tspan>{usual}</text>{text(16, y + 38, "order = " + value.replace(chr(34), "&quot;"), "m")}{row(y, jobs)}'
    body += f'\n  <path class="a" d="M{X + 5 * step - 8} 346H{X + 4}"/>{text(X + 4, 370, w["o_start"], "d")}'
    return svg('0 4 960 376', w['order_alt'], f'''{style(th, la)}

  {body}''')


# ---------------------------------------------------------------- settings
def settings(th, la):
    w = W[la]
    css = f'    .k{{font-family:{MONO};font-size:15px;font-weight:600}}\n    .w{{stroke:var(--dim);stroke-width:1.5;fill:none}}\n'
    A, B, C, base = 24, 344, 684, 172
    line = ''.join(f'<rect class="{c}" x="{A + x}" y="{base - h}" width="76" height="{h}" rx="6"/>{text(A + x + 38, base - h / 2 + 5, w[n], "on b s", "middle")}'
                   for x, n, h, c in [(0, 's_export', 44, 'green'), (84, 's_model', 100, 'pink'), (168, 's_tests', 44, 'amber')])
    page = lambda x, t: f'<g transform="translate({C + x} {base - 90})"><path class="box" d="M0 6a6 6 0 0 1 6-6h54l22 22v62a6 6 0 0 1-6 6H6a6 6 0 0 1-6-6z"/><path class="w" d="M14 24H46M14 38H66"/>{text(41, 68, t, "d s", "middle")}</g>'
    key = lambda x, y, k, v: text(x, y, k + v, 'k') + lines(x, y + 22, w[k.strip('[]')], 'd')
    return svg('0 0 960 380', w['set_alt'], f'''{style(th, la, css)}

  {line}
  <path class="floor" d="M{A - 8} {base + 8}H{A + 252}"/>
  {text(A + 122, base + 34, w['waiting'], 'b', 'middle')}

  <rect x="{B}" y="24" width="176" height="28" rx="4" fill="url(#hatch)" opacity=".8"/><rect x="{B + 66}" y="27" width="44" height="22" rx="5" fill="var(--bg)"/>{text(B + 88, 43, '15%', 's', 'middle')}
  <rect class="blue" x="{B}" y="{base - 109}" width="176" height="36" rx="6"/>{text(B + 14, base - 86, w['build'], 'on b s')}
  <rect class="pink" x="{B}" y="{base - 71}" width="176" height="36" rx="6"/>{text(B + 14, base - 48, w['s_train'], 'on b s')}{text(B + 162, base - 48, 'GPU', 'on s', 'end')}
  <rect class="apps" x="{B}" y="{base - 33}" width="176" height="33" rx="6"/>{text(B + 14, base - 11, w['apps'], 'd s')}
  <path class="wall" d="M{B - 8} 24V{base + 2}a6 6 0 0 0 6 6h180a6 6 0 0 0 6-6V24"/>
  {text(B + 88, base + 34, w['running'], 'b', 'middle')}

  {page(0, w['output'])}{page(104, w['record'])}
  {text(C + 93, base + 34, w['done'], 'b', 'middle')}

  <path d="M16 {base + 54}H944" stroke="var(--line)" stroke-width="1.5"/>
  {key(A, 254, 'big_job_wait', ' = "15m"')}
  {key(A, 326, '[folder_level]', '')}
  {key(B, 254, 'reserve', ' = "15%"')}
  {key(B, 326, 'gpu_slots', ' = "auto"')}
  {key(C, 254, 'log_keep', ' = "24h"')}
  {key(C, 326, 'keep_days', ' = 30')}''')


# ---------------------------------------------------------------- logo
# A Q: the ring is the memory of the Mac, filled with jobs. Its tail is the next job in line.
def mark(ink):
    tail = lambda g, c: f'<rect x="{68 - g}" y="{78 - g}" width="{44 + 2 * g}" height="{24 + 2 * g}" rx="{7 + g}" transform="rotate(45 90 90)" fill="{c}"/>'
    return f'''<mask id="cut"><path fill="#fff" d="M0 0h128v128H0z"/>{tail(6, '#000')}</mask>
  <clipPath id="in"><circle cx="60" cy="60" r="34"/></clipPath>
  <g mask="url(#cut)">
    <circle cx="60" cy="60" r="46" fill="none" stroke="{ink}" stroke-width="12"/>
    <g clip-path="url(#in)"><path fill="{JOB['amber']}" d="M20 40h80v18H20z"/><path fill="{JOB['blue']}" d="M20 63h80v40H20z"/></g>
  </g>
  {tail(0, JOB['pink'])}'''


def logo(th, la):
    return svg('4 4 116 116', f'{NAME} logo: a Q made of a ring with jobs in it, and the next job as its tail', mark(THEMES[th]['ink']))


# ---------------------------------------------------------------- share picture, 1280 x 640
def social(th, la):
    B = lambda x, y, wd, h, c, n, g: f'<g transform="translate({x} {y})"><rect class="{c}" width="{wd}" height="{h}" rx="10"/><text class="on b" x="20" y="{h / 2 + 8:g}" style="font-size:22px">{n}</text><text class="on" x="{wd - 20}" y="{h / 2 + 8:g}" text-anchor="end" style="font-size:22px">{g} GB</text></g>'
    big = 'style="font-size:54px;font-weight:700;letter-spacing:-1px"'
    body = f'''{style(th, 'en')}
  <rect width="1280" height="640" fill="var(--bg)"/>
  <svg x="76" y="66" width="108" height="108" viewBox="4 4 116 116">{mark(THEMES[th]['ink'])}</svg>
  <text x="204" y="140" style="font-size:52px;font-weight:700">{NAME}</text>
  <text x="76" y="270" {big}>Run as many heavy</text>
  <text x="76" y="334" {big}>jobs as fit in your</text>
  <text x="76" y="398" {big}>Mac's memory.</text>
  <text class="d" x="76" y="468" {big}>The rest wait in line.</text>
  <text class="d" x="76" y="544" style="font-size:24px">A small job queue with a command line</text>
  <text class="d" x="76" y="576" style="font-size:24px">and an MCP server for your AI agents</text>
  <rect x="904" y="64" width="300" height="62" rx="6" fill="url(#hatch)" opacity=".7"/>
  {B(904, 196, 300, 74, 'amber', 'Test suite', 5)}
  {B(904, 276, 300, 136, 'blue', 'App build', 10)}
  <rect class="apps" x="904" y="418" width="300" height="104" rx="10"/><text class="d" x="924" y="478" style="font-size:22px">macOS and apps</text>
  <path d="M892 64V522a12 12 0 0 0 12 12h300a12 12 0 0 0 12-12V64" fill="none" stroke="var(--ink)" stroke-width="5" stroke-linecap="round"/>
  <text class="b" x="1054" y="580" text-anchor="middle" style="font-size:24px">Running</text>
  <rect class="pink" x="690" y="362" width="170" height="164" rx="10"/><text class="on b" x="710" y="402" style="font-size:22px">Local model</text><text class="on" x="710" y="432" style="font-size:22px">12 GB</text>
  <path d="M676 534H872" stroke="var(--line)" stroke-width="5" stroke-linecap="round"/>
  <text class="b" x="775" y="580" text-anchor="middle" style="font-size:24px">Next</text>
  <path d="M775 340C775 -10 1054 -10 1054 40" fill="none" stroke="var(--dim)" stroke-width="4" stroke-dasharray="2 11" stroke-linecap="round"/><path d="M1042 38L1054 58L1066 38z" fill="var(--dim)"/>'''
    return svg('0 0 1280 640', f"{NAME}. Run as many heavy jobs as fit in your Mac's memory. The rest wait in line.", body).replace('<svg ', '<svg width="1280" height="640" ', 1)


def save(name, content):
    with open(os.path.join(OUT, name + '.svg'), 'w', encoding='utf-8') as f:
        f.write(content)


if __name__ == '__main__':
    for th in THEMES:
        for name, fn in [('hero', hero), ('how-it-works', flow), ('what-it-looks-at', look), ('structure', structure), ('strategy', strategy), ('agents', agents), ('settings', settings)]:
            save(f'{name}-{th}', fn(th, 'en'))
            save(f'{name}-{th}.zh-CN', fn(th, 'zh'))
        save(f'logo-{th}', logo(th, 'en'))
    save('social-preview', social('light', 'en'))
