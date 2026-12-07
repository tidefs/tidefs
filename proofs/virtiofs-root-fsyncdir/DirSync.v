(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Strings.String.
From TideGuest Require Import FileSync RootDir.
Local Open Scope N_scope.
(* The handle table belongs to this attachment. A directory completion is not
   a writeback operation; it preserves the table and emits no storage work. *)
Definition table := N -> option kind.
Definition held (dir:bool) (t:table) node fh :=
 if dir then directory (t fh) (node=?1) else
 match t fh with Some (Regular n)=>node=?n | _=>false end.
Definition status dir ro owner t node fh flags pad := FileSync.decision
 (FileSync.accepts ro owner (held dir t node fh) flags pad) FileSync.rules.
Theorem dir_ok ro o t n h f p : status true ro o t n h f p=0 <->
 ro=true /\ o=true /\ n=1 /\ t h=Some RootDir /\ p=0 /\ (f=0 \/ f=1).
Proof. unfold status,held,FileSync.rules;cbn [FileSync.decision FileSync.accepts];
 destruct ro,o;try (intuition discriminate). destruct (directory (t h) (n=?1)) eqn:D.
 - apply directory_exact in D as [K R];apply N.eqb_eq in R;subst n.
   destruct (N.eqb_spec p 0), (N.eqb_spec f 0), (N.eqb_spec f 1);cbn;intuition congruence.
 - split;[discriminate|intros (_&_&->&K&_);rewrite K in D;discriminate]. Qed.
Theorem wrong_kind t n h x f p : t h=Some(Regular x) -> status true true true t n h f p=9.
Proof. intros E;unfold status,held;rewrite E;reflexivity. Qed.
Definition released (t:table) h :table := fun k=>if k=?h then None else t k.
Theorem after_release t n h f p : status true true true (released t h) n h f p=9.
Proof. unfold status,held,released;rewrite N.eqb_refl;reflexivity. Qed.
Theorem writable_refused t n h f p : status true false true t n h f p=95.
Proof. reflexivity. Qed.
Definition step ro o t n h f p := (t,status true ro o t n h f p).
Theorem same_table ro o t n h f p : fst (step ro o t n h f p)=t.
Proof. reflexivity. Qed.
Open Scope string_scope.
Definition receiver (dir:bool) := if dir then "handles.holds_dir(node, fh)" else "handles.holds(node, fh)".
Redirect "sync-held" Eval vm_compute in ("if word(4) == 30 { "++receiver true++" } else { "++receiver false++" }").
