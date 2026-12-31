"use strict";
const libraryPanel=(()=>{
  const root=$("library-view"), folders=[["","全部文件"],["shared","共享区"],["stickers","表情库"],["sessions","会话区"],["notes","笔记"],["collections","收藏"],["archive","归档"]];
  const mini=(label,fn)=>button(label,"small secondary",fn);
  let seq=0,dir="",query="",dirty=false,busy=false;
  const leave=()=>!busy&&(!dirty||confirm("放弃尚未保存的笔记？"));
  function reset(){seq++;dir=query="";dirty=false;root.replaceChildren();}
  async function load(path=dir,filter=query,after=""){
    if(!leave())return;
    const id=++seq;
    dir=path;query=filter;dirty=false;
    if(!state.config?.can_write){root.replaceChildren(el("p","card","工作区仅对读写管理员开放。"));return;}
    const nav=el("section","life-card"), tabs=el("div","life-controls behavior-nav"), main=el("div","library-grid");
    const list=el("div","life-card"), detail=el("div","life-card");
    main.append(list,detail);
    for(const [key,name] of folders){
      const b=mini(name,()=>load(key,""));
      b.setAttribute("aria-pressed",String(key===dir.split("/")[0]));
      tabs.append(b);
    }
    const search=el("form","life-controls");
    const input=el("input","field-input");input.placeholder="搜索当前目录的名称和正文";input.value=query;input.maxLength=128;
    search.onsubmit=e=>{e.preventDefault();load(dir,input.value.trim());};
    search.append(input,mini("查找",()=>search.requestSubmit()),button(dir==="collections"?"添加收藏":"新笔记","small primary",()=>editor()));
    nav.append(tabs,search);
    root.replaceChildren(nav,main);
    detail.append(el("h3","","预览与编辑"),el("p","","点击文件查看内容。支持短文本、PNG、WebP、JPEG 和文档文字。笔记与收藏可编辑，归档保留原文件。"));
    const header=el("div","life-controls");
    if(dir)header.append(mini("上一级",()=>load(dir.split("/").slice(0,-1).join("/"),"")));
    header.append(el("strong","",dir||"工作区"));list.append(header);
    let focus=0;
    function editor(path="",data={}){
      if(!leave())return;
      ++focus;dirty=false;
      const title=el("input","field-input"), content=el("textarea","field-input"), action=el("div","life-controls");
      title.placeholder="标题";title.value=path.split("/").pop().replace(/\.md$/,"");title.disabled=!!path;title.maxLength=76;
      content.rows=14;content.placeholder="用 Markdown 记录想法…";
      content.value=data.text??(dir==="collections"?"来源链接：\n\n标签：\n\n收藏原因：\n":"");
      title.oninput=content.oninput=()=>{dirty=true;};
      const save=async archive=>{
        if(busy)return;
        if(!title.value.trim()||/[\\/]/.test(title.value)){setNotice("请使用不含路径的标题","danger");return;}
        if(archive&&!confirm("将已保存的版本移入归档？未保存的内容将丢弃。"))return;
        const baseDir=((dir==="shared"||(dir.startsWith("shared/")&&!dir.startsWith("shared/archive")))||/^sessions\/[^/]+\/[^/]+\/[^/]+\/(notes|collections)(\/|$)/.test(dir))?dir:(dir==="collections"?"shared/collections":"shared/notes");const target=path||(baseDir+"/"+title.value.trim().replace(/\.md$/,"")+".md");
        root.inert=busy=true;
        try{
          await request("/library",{method:"PUT",body:{path:target,revision:data.revision,text:content.value,archive}});
          busy=dirty=false;setNotice(archive?"已归档":"已保存");
          await load(target.split("/").slice(0,-1).join("/"),"");
        }catch(e){setNotice(e.code==="note_changed"?"文件已被修改，请保留草稿后重新打开。":e.code==="already_exists"?"同名文件已存在。":"无法保存，检查文件名和大小（上限 32 KiB）。","danger");}
        finally{busy=root.inert=false;}
      };
      action.append(button("保存文稿","small primary",()=>save(false)));
      if(path)action.append(mini("移入归档",()=>save(true)));
      detail.replaceChildren(title,content,action);(path?content:title).focus();
    }
    async function preview(path,page=1,offset=0){
      if(!leave())return;
      dirty=false;const version=++focus;
      detail.replaceChildren(el("strong","",path));
      try{
        const {data}=await request("/library?"+new URLSearchParams({path,preview:true,page,offset}));
        if(version!==focus||id!==seq)return;
        if(data.editable){editor(path,data);return;}
        if(data.image){const img=el("img");img.src=data.image;img.alt=path;detail.append(img);}
        else detail.append(el("pre","behavior-text",data.text??data.untrusted_text??""));
        if(data.next_offset)detail.append(mini("继续阅读",()=>preview(path,page,data.next_offset)));
        if(/\.(pdf|xlsx)$/i.test(path))detail.append(mini("下一页或表",()=>preview(path,page+1)));
      }catch{if(version===focus)detail.append(el("p","","暂时无法预览。请检查格式、页码、文件大小或读取组件。"));}
    }
    try{
      const {data}=await request("/library?"+new URLSearchParams({path,query,after}));
      if(id!==seq)return;
      const entries=data.entries||data.matches||[];
      for(const entry of entries){
        const full=entry.path||[path,entry.name].filter(Boolean).join("/");
        const b=button("","file-row",()=>entry.kind==="directory"?load(full,""):preview(full));
        b.append(icon(entry.kind==="directory"?"folder":"stack"),el("span","",entry.name||entry.path));
        list.append(b);
      }
      if(!entries.length)list.append(el("p","",query?"没有找到匹配文件。":"这个目录还没有文件。"));
      if(data.next_after)list.append(mini("下一页",()=>load(path,filter,data.next_after)));
      if(after)list.append(mini("回到首页",()=>load(path,filter)));
      if(data.truncated)list.append(el("p","","仅显示部分匹配，可缩小搜索范围。"));
    }catch{list.append(el("p","","请确认工作区已启用且目录可读。"));}
  }
  window.addEventListener("beforeunload",e=>{if(dirty||busy){e.preventDefault();e.returnValue=true;}});
  return {load,reset,leave,get dirty(){return dirty||busy;}};
})();
