(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Strings.String.
Require Import Rename LastLink.
Import ListNotations.
(* A new directory binding needs a linked source, an unused name and space
   in the names leaf. It never needs a second inode or displaces a binding. *)
Inductive check := Live | Vacant | Room.
Inductive choice := Missing | Occupied | Full | Bind.
Definition guards := [(Live,Missing);(Vacant,Occupied);(Room,Full)].
Definition pass live vacant room c : bool := match c with Live=>live | Vacant=>vacant | Room=>room end.
Fixpoint decide live vacant room cs := match cs with []=>Bind | (c,e)::rest=>
  if pass live vacant room c then decide live vacant room rest else e end.
Theorem admission_exact live vacant room : decide live vacant room guards =
  (if live then if vacant then if room then Bind else Full else Occupied else Missing).
Proof. destruct live,vacant,room;reflexivity. Qed.
Section Directory.
Context {Name Inode:Type} (eqn:forall x y:Name,{x=y}+{x<>y}).
Variable d:Name->option Inode.
Variable k:Name. Variable i:Inode.
Definition stage c := match c with Bind=>Rename.put eqn d k (Some i) | _=>d end.
(* The caller has an authoritative source-inode table and names map. *)
Definition plan live room :=
  decide live (match d k with Some _=>false | None=>true end) room guards.
Theorem refused_unchanged live room : plan live room<>Bind -> stage (plan live room)=d.
Proof. destruct (plan live room);simpl;intuition congruence. Qed.
Theorem alias_exact live room : plan live room=Bind ->
  live=true /\ d k=None /\ room=true /\
  forall q, stage (plan live room) q=if eqn q k then Some i else d q.
Proof.
  unfold plan;rewrite admission_exact. destruct live,(d k),room;
    try discriminate;intro H;repeat split;reflexivity.
Qed.
Theorem no_displaced_inode live room : (live=true -> linked d i) -> plan live room=Bind ->
  covered d (stage (plan live room)) None.
Proof.
  intros L P. pose proof (alias_exact _ _ P) as [A [B _]].
  rewrite P;apply link_covered;auto.
Qed.
End Directory.
Local Open Scope string_scope.
Definition fails c := match c with
 | Live=>"!s.inodes.contains_key(&n)" | Vacant=>"s.names.contains_key(name)"
 | Room=>"s.names.len() >= Tree::Names.limit()" end.
Definition effect c := match c with Missing=>"return Err(Error::NameNotFound)" | Occupied=>"return Err(Error::NameExists)" | Full=>"return Err(Error::NoSpace)" | Bind=>"s.names.insert(name.to_vec(), n);" end.
Fixpoint emit cs := match cs with []=>effect Bind | (c,e)::rest=>"if " ++ fails c ++ " { " ++ effect e ++ "; } " ++ emit rest end.
Set Printing Width 2000.
Redirect "hard-link" Eval vm_compute in ("{ " ++ emit guards ++ " }").
