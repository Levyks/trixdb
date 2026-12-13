"""Shared scratch-only memory tree experiment for tree_lab and join_lab."""


def patch_tree(src):
    tree=src/"memory_tree.rs"
    s=tree.read_text(encoding="utf8")
    s=s[:s.index("        let (root, split, inserted)")] + """
        let (split, inserted) = insert_recursive(&mut self.root,key,value);
        if inserted { self.len+=1; }
        if let Some(right)=split {
            let left=self.root.clone();
            self.root=Arc::new(Node::Branch(vec![
                Child{high:left.maximum().unwrap().clone(), ptr:left},
                Child{high:right.maximum().unwrap().clone(),ptr:Arc::new(right)},
            ]));
        }
    }
    pub(crate) fn walk(&self,start:&[u8],end:&[u8], v:&mut crate::Visitor<'_>) -> Result<(), trixdb_core::DbError>{
        visit_node(&self.root,start,end,v).map(|_|())
    }

""" + s[s.index("    /// Delete a key."):]
    s=s[:s.index("/// Returns (new_node, optional split")] + """
fn insert_recursive(ptr:&mut Arc<Node>, key:Bytes, val:Bytes)->(Option<Node>,bool){
    if Arc::strong_count(ptr)>1 {
        record_node_copy(match &**ptr {Node::Leaf(a)=>a.len(),Node::Branch(a)=>a.len()} as u64);
    }
    match Arc::make_mut(ptr) {
        Node::Leaf(a)=>{
            let i=a.partition_point(|(k,_)|k<&key);
            if i<a.len() && a[i].0==key {a[i].1=val;return(None,false);}
            a.insert(i,(key,val));
            ((a.len()>LEAF_CAPACITY).then(||Node::Leaf(a.split_off(a.len()/2))),true)
        },
        Node::Branch(a)=>{
            let i=child_index(a,&key);
            let (right,added)=insert_recursive(&mut a[i].ptr,key,val);
            if added {
                let c=&mut a[i];
                c.high=c.ptr.maximum().unwrap().clone();
            }
            if let Some(node)=right{
                a.insert(i+1,Child{high:node.maximum().unwrap().clone(),ptr:Arc::new(node)});
            }
            ((a.len()>BRANCH_CAPACITY).then(||Node::Branch(a.split_off(a.len()/2))),added)
        }
    }
}
fn visit_node(node:&Node,start:&[u8],end:&[u8],v:&mut crate::Visitor<'_>) -> Result<crate::Visit,trixdb_core::DbError>{
    use crate::Visit::{Continue,Stop};
    match node {
        Node::Leaf(a)=>{
            let pos=a.partition_point(|(k,_)|k.as_ref()<start);
            for (k,val) in &a[pos..]{
                if k.as_ref()>=end || v(k,val)?==Stop {return Ok(Stop);}
            }
        }
        Node::Branch(a)=>{
            for child in &a[child_index(a,start)..]{
                if visit_node(&child.ptr,start,end,v)?==Stop || child.high.as_ref()>=end {return Ok(Stop);}
            }
        }
    }
    Ok(Continue)
}
""" + s[s.index("/// Returns (new_node, removed)"):]
    tree.write_text(s,encoding="utf8")
    kv=src/"kv.rs"
    s=kv.read_text(encoding="utf8")
    s=s[:s.index("        for (key, value) in tree.scan(start, end)")] + "        tree.walk(start,end,visitor)\n    }\n\n"+s[s.index("    fn visit_reverse(",s.index("        for (key, value) in tree.scan(start, end)")):]
    kv.write_text(s,encoding="utf8")
