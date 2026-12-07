(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool List Strings.String Numbers.DecimalString.
Import ListNotations.
Local Open Scope N_scope.
Inductive phase := Pending | Ready | Destroyed.
Inductive work := Idle | Init | Ordinary | Forget | Destroy.
Definition may p w := match w,p with Idle,_|Init,Pending|Ordinary,Ready|Forget,Ready|Destroy,Ready=>true|_,_=>false end.
Definition short part len flags := (part=?1) && (len=?16) && (flags=?2).
Definition valid size opcode node unique ext := (size=?40) && (opcode=?38) && (node=?0) && (0<?unique) && (unique<?2^63) && (ext=?0).
Theorem short_exact p n f : short p n f=true <-> (p=1 /\ n=16) /\ f=2.
Proof. unfold short;rewrite !andb_true_iff,!N.eqb_eq;tauto. Qed.
Theorem valid_exact s o n u x : valid s o n u x=true <-> s=40 /\ o=38 /\ n=0 /\ 0<u /\ u<2^63 /\ x=0.
Proof. unfold valid;rewrite !andb_true_iff,!N.eqb_eq,!N.ltb_lt;tauto. Qed.
Inductive action := Header | Element | Publish | Stop.
Definition stages := [Header;Element;Publish;Stop].
Definition destroy p (shape header:bool) (ok:action->bool) := if may p Destroy && shape && header && forallb ok stages then Some Destroyed else None.
Theorem finish_exact p s h ok : destroy p s h ok=Some Destroyed <-> p=Ready /\ s=true /\ h=true /\ forall a,ok a=true.
Proof.
 unfold destroy. remember (may p Destroy && s && h && forallb ok stages) as good eqn:G.
 split.
 - destruct good;try discriminate. intros _. symmetry in G. apply andb_true_iff in G as [G H]. apply andb_true_iff in G as [G B]. apply andb_true_iff in G as [A C].
   destruct p;try discriminate. repeat split;auto. intro a;apply (proj1 (forallb_forall _ _) H);destruct a;cbn;auto.
 - intros [-> [-> [-> H]]]. subst good;cbn;rewrite !H;reflexivity.
Qed.
Theorem terminal w : may Destroyed w=true <-> w=Idle. Proof. destruct w;cbn;intuition discriminate. Qed.
Theorem pending_no_destroy : may Pending Destroy=false. Proof. reflexivity. Qed.
(* Lower the same predicates used by the wire checks to Rust. *)
Inductive field := Part | Len | Flags | Size | Opcode | Node | Unique | Ext.
Inductive guard := Is (f:field) (n:N) | ValidUnique.
Definition eval (env:field->N) g := match g with Is f n=>env f=?n | ValidUnique=>(0<?env Unique) && (env Unique<?2^63) end.
Definition tail_guards := [Is Part 1;Is Len 16;Is Flags 2].
Definition header_guards := [Is Size 40;Is Opcode 38;Is Node 0;ValidUnique;Is Ext 0].
Lemma tail_lowering e : forallb (eval e) tail_guards=short (e Part) (e Len) (e Flags).
Proof. unfold short;cbn [tail_guards forallb eval];destruct (e Part=?1),(e Len=?16),(e Flags=?2);reflexivity. Qed.
Lemma header_lowering e : forallb (eval e) header_guards=valid (e Size) (e Opcode) (e Node) (e Unique) (e Ext).
Proof. unfold valid;cbn [header_guards forallb eval];destruct (e Size=?40),(e Opcode=?38),(e Node=?0),(0<?e Unique),(e Unique<?2^63),(e Ext=?0);reflexivity. Qed.
Definition reply := [Header;Element;Publish].
Lemma stop_after_reply : stages=List.app reply [Stop]. Proof. reflexivity. Qed.
Open Scope string_scope.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Definition var f := match f with Part=>"part"|Len=>"len"|Flags=>"flags"|Size=>"size"|Opcode=>"opcode"|Node=>"node"|Unique=>"unique"|Ext=>"ext" end.
Definition emit g := match g with Is f n=>var f++" == "++digits n|ValidUnique=>"unique != 0 && unique >> 63 == 0" end.
Definition ops a := match a with Header=>"out.header(written, errno)?;"|Element=>"used.element(written)?;"|Publish=>"used.release()?;"|Stop=>"" end.
Redirect "destroy-tail" Eval vm_compute in (String.concat " && " (map emit tail_guards)).
Redirect "destroy-header" Eval vm_compute in (String.concat " && " (map emit header_guards)).
Redirect "destroy-reply" Eval vm_compute in ("{ let written = 16; "++String.concat " " (map ops reply)++" Ok(()) }").
