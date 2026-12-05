(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Lia.
Require Import EditRows SparseRow FileRevision.
Require Row Catalog Leaf.
Import ListNotations.

Definition desc := @EditRows.chunk Row.row.
Definition file_tag := 16.
Definition stride := Row.span Row.ref_fields.
Definition max := Leaf.format1_payload.
Definition profile_ok : Leaf.profile file_tag stride max.
Proof. unfold Leaf.profile; repeat split; apply Nat.ltb_lt || apply Nat.leb_le; vm_compute; reflexivity. Qed.
Definition position r i := Row.R i (Row.offset r) (Row.allocation r) (Row.revision r)
  (Row.payload_len r) (Row.kind r) (Row.digest r).
Definition wire c := match c:desc with EditRows.Data r=>Catalog.ref_encode r
  | EditRows.Hole w=>SparseRow.bytes (hole_row (N.of_nat w)) end.
Definition unpack b := SparseRow.Row (firstn 24 b) (Row.slice Row.ref_fields b Row.PayloadLen)
  (Row.slice Row.ref_fields b Row.Kind) (Row.slice Row.ref_fields b Row.Digest).
Definition span limit last w := length_ok limit w (negb last).
Definition decode_slot birth parent i last b : option desc :=
  let limit:=N.of_nat max in let fields:=unpack b in match classify fields with
  | InvalidRow=>None | ReadHole=>option_map (fun w=>@EditRows.Hole Row.row (N.to_nat w)) (decode_hole limit (negb last) fields)
  | VerifyReference=>match Catalog.ref_decode parent limit 1 b with None=>None | Some r=>
    match check birth (N.to_nat (Row.revision r)) (N.to_nat parent) with Admit=>
      if span limit last (Row.payload_len r) then Some (EditRows.Data (position r (N.of_nat i))) else None
    | _=>None end end end.
Definition admitted_slot birth parent i last c := match c:desc with
 | EditRows.Data r=>Row.fits r /\ Row.ordinal r=N.of_nat i /\ Catalog.valid parent (N.of_nat max) 1 r /\
    birth<=N.to_nat (Row.revision r) /\ span (N.of_nat max) last (Row.payload_len r)=true
 | EditRows.Hole w=>(N.of_nat w < FileKey.capacity 4)%N /\ span (N.of_nat max) last (N.of_nat w)=true end.
Lemma hole_fields w : unpack (wire (@EditRows.Hole Row.row w))=hole_row (N.of_nat w).
Proof. reflexivity. Qed.
Lemma without_ordinal r : Catalog.ref_encode (position r 0)=Catalog.ref_encode r.
Proof. destruct r; reflexivity. Qed.
Lemma base_fits r : Row.fits r -> Row.fits (position r 0).
Proof. intros [B D]; split; [intro f; specialize (B f); destruct f; first [exact B|reflexivity]|exact D]. Qed.
Lemma data_tag r : Row.fits r -> Row.kind r=1%N -> classify (unpack (Catalog.ref_encode r))=VerifyReference.
Proof. intros F K; apply reference_only; cbn [unpack tag]. unfold Catalog.ref_encode.
 rewrite Row.slices_inverse; [unfold Row.parts,Row.scalar; rewrite K; discriminate| |apply Row.parts_shaped,F|simpl;tauto].
 pose proof Row.fields_unique as U; now inversion U. Qed.
Theorem slot_roundtrip birth parent i last c : admitted_slot birth parent i last c ->
 decode_slot birth parent i last (wire c)=Some c.
Proof.
 destruct c as [r|w].
 - intros [F [O [V [B W]]]]. destruct V as [A [R [L K]]]. cbn [wire]; unfold decode_slot; cbv zeta.
   rewrite data_tag by assumption. assert (P:Catalog.ref_decode parent (N.of_nat max) 1 (Catalog.ref_encode r)=Some (position r 0)).
   { apply Catalog.ref_decode_exact. split; [apply Row.pack_length, Row.parts_shaped,F|]. split.
     - rewrite <-without_ordinal; apply Catalog.ref_roundtrip; [apply base_fits,F|reflexivity].
     - unfold Catalog.valid,position; cbn; auto. }
   rewrite P. cbn [position Row.revision Row.payload_len]. rewrite (proj2 (window_exact birth (N.to_nat (Row.revision r)) (N.to_nat parent)) ltac:(lia)), W.
   f_equal; f_equal; destruct r; cbn in O; subst; reflexivity.
 - intros [Fit W]. unfold decode_slot; cbv zeta. rewrite hole_fields.
   assert (H: classify (hole_row (N.of_nat w))=ReadHole) by (apply hole_fields_exact; repeat split).
   rewrite H,hole_round_trip by assumption. cbn; now rewrite Nat2N.id.
Qed.
Lemma slot_width birth parent i last c : admitted_slot birth parent i last c -> length (wire c)=stride.
Proof. destruct c; [intros [F _]; apply Row.pack_length,Row.parts_shaped,F|intros; apply hole_stride]. Qed.
Fixpoint read_slots birth parent i (rs:list (list N)) := match rs with []=>Some [] | r::rest=>
  match decode_slot birth parent i (match rest with []=>true|_=>false end) r with Some c=>
    option_map (cons c) (read_slots birth parent (S i) rest) | None=>None end end.
Fixpoint good birth parent i (cs:list desc) := match cs with []=>True | c::rest=>
  admitted_slot birth parent i (match rest with []=>true|_=>false end) c /\ good birth parent (S i) rest end.
Lemma rows_roundtrip birth parent i cs : good birth parent i cs ->
 read_slots birth parent i (map wire cs)=Some cs /\ Leaf.uniform stride (map wire cs).
Proof. revert i; induction cs as [|c rest IH]; intros i G; [split; constructor|].
 destruct G as [H G]; destruct (IH _ G) as [Tail U]. cbn [map read_slots].
 destruct rest; cbn [map] in *; rewrite slot_roundtrip by exact H; rewrite Tail; split; [reflexivity|constructor; eauto using slot_width|reflexivity|constructor; eauto using slot_width]. Qed.
(* Only a single hole is canonical as a one-row map; single data is direct. *)
Definition map_form cs := match cs:list desc with []|[EditRows.Data _]=>false|_=>true end.
Definition encode_map cs := Leaf.encode file_tag stride (map wire cs).
Definition decode_map birth parent b := match Leaf.decode max file_tag stride b with None=>None | Some rs=>
 match read_slots birth parent 0 rs with Some cs=>if map_form cs then Some cs else None | None=>None end end.
Theorem file_map_roundtrip birth parent cs : good birth parent 0 cs -> length cs<=Leaf.limit max stride ->
 map_form cs=true -> decode_map birth parent (encode_map cs)=Some cs.
Proof. intros G Cap Form; destruct (rows_roundtrip _ _ _ _ G) as [R U].
 unfold decode_map,encode_map; rewrite Leaf.leaf_roundtrip by (rewrite ?length_map; auto using profile_ok).
 now rewrite R,Form. Qed.
Theorem accepted_leaf_exact birth parent b cs : decode_map birth parent b=Some cs ->
 exists rs, b=Leaf.encode file_tag stride rs /\ Leaf.uniform stride rs /\
 length rs<=Leaf.limit max stride /\ read_slots birth parent 0 rs=Some cs /\ map_form cs=true.
Proof. unfold decode_map; destruct (Leaf.decode _ _ _ _) as [rs|] eqn:E; try discriminate.
 destruct (read_slots _ _ _ _) as [xs|] eqn:R; try discriminate; destruct (map_form xs) eqn:F; try discriminate.
 intros [= <-]. apply (Leaf.leaf_exact _ _ _ _ _ profile_ok) in E; exists rs; tauto. Qed.
