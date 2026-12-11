From Stdlib Require Import ZArith List Lia.
Import ListNotations.
Open Scope Z_scope.

(* The peer link excludes the old range, the live frames, and the selected
   inventory. Its supplied usable gaps must enumerate that complement. *)
Definition fits_gap (bytes : Z) (gaps : list Z) : Prop :=
  exists gap, In gap gaps /\ bytes <= gap.

Theorem one_range_reserve_not_funded_by_other_gaps gaps reserve need limit :
  Forall (fun width => width <= limit) gaps ->
  0 <= need -> limit < reserve -> ~ fits_gap (reserve + 96 + need) gaps.
Proof.
  intros H Hneed Hlimit [gap [Hin Hfit]].
  rewrite Forall_forall in H. specialize (H gap Hin). lia.
Qed.

Record interval := I { first : Z; stop : Z }.
Definition width a := stop a - first a.
Definition inside a b := first b <= first a /\ stop a <= stop b.
Definition separate a b := stop a <= first b \/ stop b <= first a.

(* A framed body gets one contiguous allocation. Adjacent serial allocations
   can share a window but never the same bytes. This does not select a root. *)
Definition double_placement body seal (gap : interval) : Prop :=
  exists a b, inside a gap /\ inside b gap /\ separate a b /\
              body <= width a /\ seal <= width b.

Theorem detached_and_ordered_cannot_double_count gap body seal :
  width gap < body + seal -> ~ double_placement body seal gap.
Proof.
  intros H [a [b [[Ha H'a] [[Hb H'b] [Hsep [Hbody Hseal]]]]]].
  unfold width in *. destruct Hsep; lia.
Qed.

(* 131116 encoded bytes, plus 224 bytes of raw framing per full leaf.
   The captures bound the single-link target by its largest eligible gap. *)
Example early_gap_cannot_place_full_leaf :
  ~ fits_gap (131116 + 224) [73580; 64792; 4096; 652; 276].
Proof. intros [g [Hg Hfit]]. cbn in Hg. intuition lia. Qed.

Example later_gap_holds_bodies_but_not_reserve_and_seal :
  8 * 131340 <= 1182060 /\
  ~ fits_gap (8371200 + 96 + 114991) [1182060].
Proof.
  split; [lia|].
  apply (one_range_reserve_not_funded_by_other_gaps _ _ _ 1182060);
    repeat constructor; lia.
Qed.

(* At this later Writeback cut, even omitting the immutable parent and
   signed root would not make the ordinary receipt/reference stream fit. *)
Example captured_writeback_body_stage_refuses_before_parent :
  6817 - 12 * 493 = 901 /\ 6817 < 12 * 493 + 11 * 96.
Proof. lia. Qed.

Print Assumptions one_range_reserve_not_funded_by_other_gaps.
Print Assumptions detached_and_ordered_cannot_double_count.
Print Assumptions early_gap_cannot_place_full_leaf.
Print Assumptions later_gap_holds_bodies_but_not_reserve_and_seal.
Print Assumptions captured_writeback_body_stage_refuses_before_parent.
