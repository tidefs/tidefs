(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import RenameEffects RenameGeneration.
Local Open Scope string_scope.
(* Staging errors have already returned through Rust's ?. These are the two
   successful outcomes its RenameEffect can carry. 'displaced' is the real
   payload, not the sample used to evaluate the revision branch. *)
Definition publish (m:Rename.mode) := match target m with
| OppositeNames=>"self.finish_exchange(id, s, g, [from, to], FreshMember::publish_root)"
| Names=>"self.finish_move(id, s, g, ([from, to], mode, displaced), FreshMember::publish_root)" end.
Definition render (o:outcome unit) := match schedule o with
| NeedRevision _=>"{
        let g = self.revision()?;
        match mode {
            crate::RenameMode::Exchange => " ++ publish Rename.Exchange ++ ",
            crate::RenameMode::Replace => " ++ publish Rename.Replace ++ ",
            crate::RenameMode::NoReplace => " ++ publish Rename.NoReplace ++ ",
        }
    }"
| Return NoChange=>"rename_keep::check(&mut self.member, id, [from, to], mode, source, cached)"
| Return _=>"compile_error!()" end.
Definition expr := "match effect {
    RenameEffect::Keep => " ++ render NoChange ++ ",
    RenameEffect::Publish(displaced) => " ++ render (Publish None) ++ ",
}".
Set Printing Width 2000.
Redirect "rename-generation" Eval vm_compute in expr.
