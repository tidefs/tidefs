(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool Arith.PeanoNat Lia.
Require Import EditBytes.
Import ListNotations.

(* A present placement supplies its authenticated length. An absent placement
   may be a hole or beyond old EOF. Never inspect bytes to infer allocation. *)
Inductive staging := Retain | Sparse | Build.
Definition route_with {P R} (choose:P->R->R->R) (both either:P->P->P) (keep hole fresh:R)
  touched punch missing covered same nonempty blank :=
  choose touched (choose (both punch (either missing covered)) hole fresh)
    (choose same keep (choose (both nonempty blank) hole fresh)).
Definition route := route_with (fun b x y => if b:bool then x else y) andb orb Retain Sparse Build.
Definition punched op := match op with Write=>false | Punch=>true end.
Definition choice (prior:option nat) size touched op covered :=
  let missing := match prior with None=>true|_=>false end in
  let same := match prior with Some n=>n=?size|_=>false end in
  let blank := match prior with Some n=>n=?0|_=>true end in
  route touched (punched op) missing covered same (0<?size) blank.
Theorem retain_exact prior size hit op cover : choice prior size hit op cover=Retain <-> hit=false /\ prior=Some size.
Proof. destruct prior as [n|], hit,op,cover; cbn [choice route route_with punched];
  repeat match goal with |- context[?b && ?c] => destruct (b && c) end;
  try destruct (Nat.eqb_spec n size); cbn; intuition congruence. Qed.
Theorem hole_exact prior size hit op cover : choice prior size hit op cover=Sparse <->
  (hit=true /\ op=Punch /\ (prior=None \/ cover=true)) \/
  (hit=false /\ 0<size /\ (prior=None \/ prior=Some 0)).
Proof. destruct prior as [n|], hit,op,cover; cbn [choice route route_with punched];
  repeat match goal with |- context [Nat.eqb ?a ?b] => destruct (Nat.eqb_spec a b)
    | |- context [Nat.ltb ?a ?b] => destruct (Nat.ltb_spec a b) end; cbn; intuition (try congruence; try lia); match goal with H:Some _=Some _ |- _ => injection H; lia end. Qed.
Theorem touched_write_allocates prior size covered : choice prior size true Write covered=Build.
Proof. destruct prior; reflexivity. Qed.
Theorem partial_punch_allocated n size : choice (Some n) size true Punch false=Build.
Proof. reflexivity. Qed.
Section Content.
Context {Byte:Type} (zero:Byte).
Definition payload (old:option (list Byte)) := match old with None=>[] | Some xs=>xs end.
Definition plan_chunk old base size start span op := let '(lo,hi) := overlap base size start span in
  choice (option_map (@length Byte) old) size (lo<?hi) op (hi-lo=?size).
Definition stage_content old base size start span op bs := match plan_chunk old base size start span op with
  | Retain=>payload old | Sparse=>repeat zero size | Build=>apply_edit zero op bs (payload old) base size start span end.
Theorem stage_exact old base size start span op bs : (op=Write -> length bs=span) ->
  let staged := stage_content old base size start span op bs in
  length staged=size /\ forall j, j<size -> nth j staged zero=expected zero op bs (payload old) base start span j.
Proof.
  intro Input. unfold stage_content,plan_chunk,overlap,overlap_with.
  set (lo:=Nat.max start base); set (hi:=Nat.min (start+span) (base+size)).
  set (hit:=lo<?hi); set (cover:=hi-lo=?size).
  assert (Miss: hit=false -> forall j, j<size -> ((start<=?base+j) && (base+j<?start+span))%bool=false).
  { unfold hit,lo,hi. intros H j J; apply Nat.ltb_ge in H; destruct (Nat.leb_spec start (base+j)), (Nat.ltb_spec (base+j) (start+span)); cbn; auto; lia. }
  assert (All: hit=true -> cover=true -> forall j, j<size -> ((start<=?base+j) && (base+j<?start+span))%bool=true).
  { unfold hit,cover,lo,hi. intros H C j J; apply Nat.ltb_lt in H; apply Nat.eqb_eq in C.
    destruct (Nat.leb_spec start (base+j)), (Nat.ltb_spec (base+j) (start+span)); cbn; auto; lia. }
  destruct (choice (option_map (@length Byte) old) size hit op cover) eqn:S.
  - apply retain_exact in S as [H E]; destruct old as [xs|]; [|discriminate]. cbn in E. injection E as E.
    split; [exact E|]. intros; unfold expected; rewrite Miss by auto; reflexivity.
  - apply hole_exact in S. split; [apply repeat_length|]. intro j; intro J; rewrite nth_repeat; unfold expected.
    destruct S as [[H [-> [No|C]]]|[H [Non [No|Empty]]]].
    + destruct old; [discriminate|]. cbn [payload input_byte]. destruct ((_<=?_) && (_<?_))%bool; auto. destruct j; auto.
    + rewrite All by auto; reflexivity.
    + rewrite Miss by auto. destruct old; [discriminate|]. destruct j; auto.
    + rewrite Miss by auto. destruct old as [[|b xs]|]; try discriminate. destruct j; auto.
  - apply bytes_exact; exact Input.
Qed.
Corollary shortcut_as_rebuild old base size start span op bs : (op=Write -> length bs=span) ->
  stage_content old base size start span op bs=apply_edit zero op bs (payload old) base size start span.
Proof. intro Input. pose proof (stage_exact old base size start span op bs Input) as [A B].
  pose proof (bytes_exact zero op bs (payload old) base size start span Input) as [C D].
  apply (nth_ext _ _ zero zero); [lia|]. intros j J; rewrite B,D by lia; reflexivity. Qed.
End Content.
