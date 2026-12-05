(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Arith.PeanoNat Bool.Bool.
Require CrashFileView RecoveredRead FileMapCanonical FileMapWire SparseRead SparseSeek FileLength Frame Row EditRows.
Import ListNotations.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (member:Frame.member) (size:N) (edge:CrashFileView.edge).
Local Abbreviation descriptor := (CrashFileView.descriptor hash member size disk edge).
Local Abbreviation fetch := (CrashFileView.root_fetch hash member size disk edge).
Variable same:forall x y:list FileMapWire.desc,{x=y}+{x<>y}.
(* The retained handle names a particular metadata root, including its key
   and digest. A new pathname lookup would be wrong after last unlink. *)
Definition agree root cached := match fetch Frame.Metadata root with Some b=>match FileMapCanonical.stream_map (N.to_nat (CrashFileView.inode edge)) (Row.revision root) b with Some actual=>if same actual cached then true else false|None=>false end|None=>false end.
Lemma map_exact root cached : CrashFileView.root_ref edge=Some (Frame.Metadata,root) -> agree root cached=true <-> descriptor=Some(CrashFileView.Indirect cached).
Proof. intro R;unfold agree,CrashFileView.descriptor;rewrite R;destruct (fetch _ _);[destruct (FileMapCanonical.stream_map _ _ _)|];cbn [option_map];try destruct (same _ _);intuition congruence. Qed.
Local Abbreviation inode := (CrashFileView.inode edge).
Local Abbreviation owner := (CrashFileView.dataset edge).
Local Abbreviation bytes := (RecoveredRead.logical_bytes hash disk member size owner inode).
Definition read root cached off count := if agree root cached then RecoveredRead.clipped hash disk member size owner inode cached (CrashFileView.eof (CrashFileView.Indirect cached)) off count else None.
Theorem range_exact root cached off count out : CrashFileView.root_ref edge=Some (Frame.Metadata,root) -> read root cached off count=Some out <-> descriptor=Some(CrashFileView.Indirect cached) /\ SparseRead.collect (SparseRead.slice off count (flat_map bytes cached))=Some out.
Proof. intro R;unfold read;destruct (agree _ _) eqn:G;[|split;[discriminate|intros [D _];apply (map_exact _ _ R) in D;congruence]]. pose proof (proj1 (map_exact _ _ R) G) as D. pose proof D as A;unfold CrashFileView.descriptor in A;rewrite R in A;destruct (fetch _ _) eqn:F;try discriminate;destruct (FileMapCanonical.stream_map _ _ _) as [xs|] eqn:C;try discriminate;injection A as ->;cbn [CrashFileView.eof];rewrite (RecoveredRead.recovered_read _ _ _ _ _ _ _ _ _ _ _ _ C);tauto. Qed.
Definition run (c:FileMapWire.desc) := (match c with EditRows.Data _=>true|_=>false end,RecoveredRead.width c).
Definition seek root cached off want := if agree root cached then Some(SparseSeek.seek want off (map run cached)) else None.
Theorem seek_exact root cached off want answer : CrashFileView.root_ref edge=Some(Frame.Metadata,root) -> seek root cached off want=Some answer -> descriptor=Some(CrashFileView.Indirect cached) /\ SparseSeek.answer (SparseSeek.eligible want off (map run cached)) answer.
Proof. intro R;unfold seek;destruct (agree _ _) eqn:C;try discriminate;intros [= <-];split;[now apply (map_exact _ _ R)|apply SparseSeek.seek_is_first]. Qed.
Theorem damaged_map root cached off count want : CrashFileView.root_ref edge=Some(Frame.Metadata,root) -> descriptor<>Some(CrashFileView.Indirect cached) -> read root cached off count=None /\ seek root cached off want=None.
Proof. intros R D;unfold read,seek;destruct (agree _ _) eqn:C;auto;apply (map_exact _ _ R) in C;contradiction. Qed.
Theorem hole_bytes root w off count : CrashFileView.root_ref edge=Some(Frame.Metadata,root) -> descriptor=Some(CrashFileView.Indirect [EditRows.Hole w]) -> read root [EditRows.Hole w] off count=Some(repeat 0%N (Nat.min count (w-off))).
Proof. intros R D;apply (range_exact _ _ _ _ _ R);split;[exact D|cbn [flat_map RecoveredRead.logical_bytes];rewrite app_nil_r,SparseRead.slice_repeat;apply SparseRead.collect_zeros]. Qed.
End Medium.
