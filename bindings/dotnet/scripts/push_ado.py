"""Push only TrixDB 0.1.2, using the shared HTTPS helper and stdin key input."""
from push import main

if __name__ == "__main__":
    main(("TrixDB",), "0.1.2")
