(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import SparseSeek.
Local Open Scope string_scope.
Definition plus (a b:string) := "(" ++ a ++ " + " ++ b ++ ")".
Definition high (a b:string) := a ++ ".max(" ++ b ++ ")".
Definition lt (a b:string) := a ++ " < " ++ b.
Definition both (a b:string) := a ++ " && " ++ b.
Definition choose (p x:string) := "if " ++ p ++ " { return Some(" ++ x ++ "); }".
Definition render_fallback (o:option string) := match o with Some s => "Some(" ++ s ++ ")" | None => "None" end.
Definition render_seek := "{
    let eof = self.len() as u64;
    if offset >= eof { return None; }
    let direct = [Chunk::Data(self.root)];
    let chunks = self.indirect.as_deref().unwrap_or(&direct);
    let mut base = 0u64;
    for chunk in chunks {
        let width = chunk.len() as u64;
        let matches = matches!(chunk, Chunk::Data(_)) == (region == crate::FileRegion::Data);
        " ++ probe_with plus high lt both choose "base" "offset" "width" "matches" ++ "
        base += width;
    }
    match region {
        crate::FileRegion::Data => " ++ render_fallback (fallback true "eof") ++ ",
        crate::FileRegion::Hole => " ++ render_fallback (fallback false "eof") ++ ",
    }
}".
Set Printing Width 2000.
Redirect "sparse-seek" Eval vm_compute in render_seek.
