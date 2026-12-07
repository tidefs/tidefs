
module Nat =
 struct
  (** val ltb : int -> int -> bool **)

  let ltb n m =
    (<=) (Stdlib.Int.succ n) m
 end

(** val map : ('a1 -> 'a2) -> 'a1 list -> 'a2 list **)

let rec map f = function
| [] -> []
| a :: l0 -> (f a) :: (map f l0)

(** val seq : int -> int -> int list **)

let rec seq start len =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> [])
    (fun len0 -> start :: (seq (Stdlib.Int.succ start) len0))
    len

type name =
| Head
| Slot of int
| Last

type op =
| Copy of name * name
| Move of name * name
| Remove of name

(** val extend : int -> op **)

let extend n =
  Copy
    (((fun fO fS n -> if n=0 then fO () else fS (n-1))
        (fun _ -> Head)
        (fun i -> Slot i)
        n),
    (Slot n))

(** val finish : int -> op list **)

let finish n =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> [])
    (fun i -> (Move ((Slot i),
    Last)) :: (map (fun k -> Remove (Slot k)) (seq 0 i)))
    n

(** val image : 'a1 -> 'a1 option -> int -> name -> 'a1 option **)

let image head last n = function
| Head -> Some head
| Slot i -> if Nat.ltb i n then Some head else None
| Last -> last

(** val next_tail : 'a1 -> 'a1 option -> int -> 'a1 option **)

let next_tail h prev n =
  (fun fO fS n -> if n=0 then fO () else fS (n-1))
    (fun _ -> prev)
    (fun _ -> Some h)
    n
